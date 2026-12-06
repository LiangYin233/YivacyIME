use super::*;

#[implement(ITfDisplayAttributeInfo)]
struct CompositionAttributeInfo {
    _lifetime: ObjectLifetime,
}

impl ITfDisplayAttributeInfo_Impl for CompositionAttributeInfo_Impl {
    fn GetGUID(&self) -> windows::core::Result<GUID> {
        guard_com("CompositionAttributeInfo::GetGUID", || {
            Ok(GUID_YIVACY_COMPOSITION_ATTRIBUTE)
        })
    }

    fn GetDescription(&self) -> windows::core::Result<BSTR> {
        guard_com("CompositionAttributeInfo::GetDescription", || {
            Ok(BSTR::from("Yivacy composition"))
        })
    }

    fn GetAttributeInfo(&self, attribute: *mut TF_DISPLAYATTRIBUTE) -> windows::core::Result<()> {
        guard_com("CompositionAttributeInfo::GetAttributeInfo", || {
            if attribute.is_null() {
                return Err(E_POINTER.into());
            }
            // Leave crText unspecified so the host application chooses the text color.
            let value = TF_DISPLAYATTRIBUTE {
                lsStyle: TF_LS_SOLID,
                crLine: TF_DA_COLOR {
                    r#type: TF_CT_COLORREF,
                    Anonymous: TF_DA_COLOR_0 {
                        cr: COLORREF(0x00a05a00),
                    },
                },
                ..Default::default()
            };
            // SAFETY: the caller supplied a non-null output pointer for this COM method.
            unsafe { *attribute = value };
            Ok(())
        })
    }

    fn SetAttributeInfo(
        &self,
        _attribute: *const TF_DISPLAYATTRIBUTE,
    ) -> windows::core::Result<()> {
        Ok(())
    }

    fn Reset(&self) -> windows::core::Result<()> {
        Ok(())
    }
}

#[implement(IEnumTfDisplayAttributeInfo)]
struct CompositionAttributeEnumerator {
    yielded: Cell<bool>,
    _lifetime: ObjectLifetime,
}

impl IEnumTfDisplayAttributeInfo_Impl for CompositionAttributeEnumerator_Impl {
    fn Clone(&self) -> windows::core::Result<IEnumTfDisplayAttributeInfo> {
        guard_com("CompositionAttributeEnumerator::Clone", || {
            Ok(CompositionAttributeEnumerator {
                yielded: Cell::new(self.yielded.get()),
                _lifetime: ObjectLifetime::new(),
            }
            .into())
        })
    }

    fn Next(
        &self,
        count: u32,
        values: *mut Option<ITfDisplayAttributeInfo>,
        fetched: *mut u32,
    ) -> windows::core::Result<()> {
        guard_com("CompositionAttributeEnumerator::Next", || {
            if !fetched.is_null() {
                // SAFETY: a non-null fetched pointer is the caller's output slot.
                unsafe { fetched.write(0) };
            }
            if count == 0 {
                return Ok(());
            }
            if count > 1 && fetched.is_null() {
                return Err(E_POINTER.into());
            }
            if values.is_null() {
                return Err(E_POINTER.into());
            }
            if self.yielded.get() {
                return Err(windows::core::Error::from_hresult(S_FALSE));
            }

            let value: ITfDisplayAttributeInfo = CompositionAttributeInfo {
                _lifetime: ObjectLifetime::new(),
            }
            .into();
            // SAFETY: COM supplies an output array with at least `count` entries.
            // `write` initializes the output slot without reading its prior bytes.
            unsafe { values.write(Some(value)) };
            self.yielded.set(true);
            if !fetched.is_null() {
                // SAFETY: a non-null fetched pointer is the caller's output slot.
                unsafe { fetched.write(1) };
            }
            if count == 1 {
                return Ok(());
            }
            Err(windows::core::Error::from_hresult(S_FALSE))
        })
    }

    fn Reset(&self) -> windows::core::Result<()> {
        guard_com("CompositionAttributeEnumerator::Reset", || {
            self.yielded.set(false);
            Ok(())
        })
    }

    fn Skip(&self, count: u32) -> windows::core::Result<()> {
        guard_com("CompositionAttributeEnumerator::Skip", || {
            if count == 0 {
                return Ok(());
            }
            if self.yielded.replace(true) {
                return Err(windows::core::Error::from_hresult(S_FALSE));
            }
            if count == 1 {
                Ok(())
            } else {
                Err(windows::core::Error::from_hresult(S_FALSE))
            }
        })
    }
}

impl ITfDisplayAttributeProvider_Impl for TextService_Impl {
    fn EnumDisplayAttributeInfo(&self) -> windows::core::Result<IEnumTfDisplayAttributeInfo> {
        guard_com("TextService::EnumDisplayAttributeInfo", || {
            Ok(CompositionAttributeEnumerator {
                yielded: Cell::new(false),
                _lifetime: ObjectLifetime::new(),
            }
            .into())
        })
    }

    fn GetDisplayAttributeInfo(
        &self,
        guid: *const GUID,
    ) -> windows::core::Result<ITfDisplayAttributeInfo> {
        guard_com("TextService::GetDisplayAttributeInfo", || {
            if guid.is_null() {
                return Err(E_POINTER.into());
            }
            if unsafe { *guid } == GUID_YIVACY_COMPOSITION_ATTRIBUTE {
                Ok(CompositionAttributeInfo {
                    _lifetime: ObjectLifetime::new(),
                }
                .into())
            } else {
                Err(E_NOINTERFACE.into())
            }
        })
    }
}

#[cfg(test)]
mod tests {
    include!("tests.rs");
    yivacy_tests!(display_attributes);
}

use super::*;

#[implement(ITfDisplayAttributeInfo)]
struct CompositionAttributeInfo;

impl ITfDisplayAttributeInfo_Impl for CompositionAttributeInfo_Impl {
    fn GetGUID(&self) -> windows::core::Result<GUID> {
        Ok(GUID_YIVACY_COMPOSITION_ATTRIBUTE)
    }

    fn GetDescription(&self) -> windows::core::Result<BSTR> {
        Ok(BSTR::from("Yivacy composition"))
    }

    fn GetAttributeInfo(&self, attribute: *mut TF_DISPLAYATTRIBUTE) -> windows::core::Result<()> {
        if attribute.is_null() {
            return Err(E_POINTER.into());
        }
        let mut value = TF_DISPLAYATTRIBUTE::default();
        value.crText = TF_DA_COLOR {
            r#type: TF_CT_COLORREF,
            Anonymous: TF_DA_COLOR_0 {
                cr: COLORREF(0x00000000),
            },
        };
        value.lsStyle = TF_LS_SOLID;
        value.crLine = TF_DA_COLOR {
            r#type: TF_CT_COLORREF,
            Anonymous: TF_DA_COLOR_0 {
                cr: COLORREF(0x00a05a00),
            },
        };
        // SAFETY: the caller supplied a non-null output pointer for this COM method.
        unsafe { *attribute = value };
        Ok(())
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
}

impl IEnumTfDisplayAttributeInfo_Impl for CompositionAttributeEnumerator_Impl {
    fn Clone(&self) -> windows::core::Result<IEnumTfDisplayAttributeInfo> {
        Ok(CompositionAttributeEnumerator {
            yielded: Cell::new(self.yielded.get()),
        }
        .into())
    }

    fn Next(
        &self,
        count: u32,
        values: *mut Option<ITfDisplayAttributeInfo>,
        fetched: *mut u32,
    ) -> windows::core::Result<()> {
        if values.is_null() || fetched.is_null() {
            return Err(E_POINTER.into());
        }
        // SAFETY: COM supplies an output array with at least `count` entries.
        unsafe { *fetched = 0 };
        if count == 0 || self.yielded.replace(true) {
            return Ok(());
        }
        // SAFETY: the output array and fetched pointer were validated above.
        unsafe {
            *values = Some(CompositionAttributeInfo.into());
            *fetched = 1;
        }
        Ok(())
    }

    fn Reset(&self) -> windows::core::Result<()> {
        self.yielded.set(false);
        Ok(())
    }

    fn Skip(&self, count: u32) -> windows::core::Result<()> {
        if count > 0 {
            self.yielded.set(true);
        }
        Ok(())
    }
}

/// Keeps the COM DLL loaded while an implementation object is alive.

impl ITfDisplayAttributeProvider_Impl for TextService_Impl {
    fn EnumDisplayAttributeInfo(&self) -> windows::core::Result<IEnumTfDisplayAttributeInfo> {
        Ok(CompositionAttributeEnumerator {
            yielded: Cell::new(false),
        }
        .into())
    }

    fn GetDisplayAttributeInfo(
        &self,
        guid: *const GUID,
    ) -> windows::core::Result<ITfDisplayAttributeInfo> {
        if guid.is_null() {
            return Err(E_POINTER.into());
        }
        if unsafe { *guid } == GUID_YIVACY_COMPOSITION_ATTRIBUTE {
            Ok(CompositionAttributeInfo.into())
        } else {
            Err(E_NOINTERFACE.into())
        }
    }
}

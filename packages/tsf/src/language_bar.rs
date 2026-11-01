use super::{request_settings_window, tsf_debug, ObjectLifetime, CLSID_YIVACY_IME};
use crate::bridge::InputMode;
use std::cell::{Cell, RefCell};
use std::rc::Rc;
use windows::core::{implement, IUnknown, Interface, Ref, BSTR, GUID, PCWSTR};
use windows::Win32::Foundation::{E_INVALIDARG, E_NOINTERFACE, E_POINTER, RECT};
use windows::Win32::System::Variant::{VARIANT_0, VARIANT_0_0, VARIANT_0_0_0, VT_I4};
use windows::Win32::UI::TextServices::{
    ITfCompartment, ITfLangBarItem, ITfLangBarItemButton, ITfLangBarItemButton_Impl,
    ITfLangBarItemMgr, ITfLangBarItemSink, ITfLangBarItem_Impl, ITfMenu, ITfSource, ITfSource_Impl,
    GUID_LBI_INPUTMODE, TF_CONVERSIONMODE_ALPHANUMERIC, TF_CONVERSIONMODE_NATIVE,
    TF_LANGBARITEMINFO, TF_LBI_CLK_LEFT, TF_LBI_CLK_RIGHT, TF_LBI_ICON, TF_LBI_STATUS,
    TF_LBI_STATUS_BTN_TOGGLED, TF_LBI_STYLE_BTN_BUTTON, TF_LBI_STYLE_SHOWNINTRAY, TF_LBI_TEXT,
    TF_LBI_TOOLTIP,
};

#[derive(Clone)]
pub(crate) struct LanguageBarRegistration {
    pub(crate) manager: ITfLangBarItemMgr,
    pub(crate) item: ITfLangBarItem,
}

pub(crate) struct LanguageBarState {
    mode: Cell<InputMode>,
    input_open: Cell<bool>,
    generation: Cell<u64>,
    thread_id: Cell<u32>,
    compartment: RefCell<Option<ITfCompartment>>,
    open_compartment: RefCell<Option<ITfCompartment>>,
    sink: RefCell<Option<ITfLangBarItemSink>>,
}

impl Default for LanguageBarState {
    fn default() -> Self {
        Self {
            mode: Cell::new(InputMode::Chinese),
            input_open: Cell::new(true),
            generation: Cell::new(0),
            thread_id: Cell::new(0),
            compartment: RefCell::new(None),
            open_compartment: RefCell::new(None),
            sink: RefCell::new(None),
        }
    }
}

impl LanguageBarState {
    pub(crate) fn mode(&self) -> InputMode {
        self.mode.get()
    }
    pub(crate) fn input_open(&self) -> bool {
        self.input_open.get()
    }
    pub(crate) fn generation(&self) -> u64 {
        self.generation.get()
    }
    pub(crate) fn reset(
        &self,
        thread_id: u32,
        compartment: ITfCompartment,
        open_compartment: ITfCompartment,
    ) {
        self.thread_id.set(thread_id);
        self.compartment.borrow_mut().replace(compartment);
        self.open_compartment.borrow_mut().replace(open_compartment);
        self.mode.set(InputMode::Chinese);
        self.input_open.set(true);
        self.generation.set(self.generation.get().wrapping_add(1));
        self.refresh();
    }

    /// Refreshes input state changed by the text host or another text service.
    pub(crate) fn refresh(&self) {
        let conversion = self
            .compartment
            .borrow()
            .as_ref()
            .and_then(compartment_value);
        let open = self
            .open_compartment
            .borrow()
            .as_ref()
            .and_then(compartment_value);
        if self.update_from_values(conversion, open) {
            self.notify_item_updated();
        }
    }

    fn update_from_values(&self, conversion: Option<i32>, open: Option<i32>) -> bool {
        let mode = conversion.map_or(self.mode.get(), |value| {
            if value & TF_CONVERSIONMODE_NATIVE as i32 != 0 {
                InputMode::Chinese
            } else {
                InputMode::English
            }
        });
        let input_open = open.map_or(self.input_open.get(), |value| value != 0);
        let changed = mode != self.mode.get() || input_open != self.input_open.get();
        if changed {
            self.mode.set(mode);
            self.input_open.set(input_open);
            self.generation.set(self.generation.get().wrapping_add(1));
        }
        changed
    }

    fn notify_item_updated(&self) {
        if let Some(sink) = self.sink.borrow().as_ref() {
            if let Err(error) = unsafe { sink.OnUpdate(TF_LBI_STATUS | TF_LBI_ICON) } {
                tsf_debug(&format!("language bar mode update failed: {error}"));
            }
        }
    }

    pub(crate) fn clear(&self) {
        self.thread_id.set(0);
        self.compartment.borrow_mut().take();
        self.open_compartment.borrow_mut().take();
        self.sink.borrow_mut().take();
    }
    pub(crate) fn toggle(&self) -> windows::core::Result<()> {
        let next = match self.mode() {
            InputMode::Chinese => InputMode::English,
            InputMode::English => InputMode::Chinese,
        };
        let conversion = match next {
            InputMode::Chinese => TF_CONVERSIONMODE_NATIVE,
            InputMode::English => TF_CONVERSIONMODE_ALPHANUMERIC,
        };
        let value = VARIANT_0 {
            Anonymous: std::mem::ManuallyDrop::new(VARIANT_0_0 {
                vt: VT_I4,
                wReserved1: 0,
                wReserved2: 0,
                wReserved3: 0,
                Anonymous: VARIANT_0_0_0 {
                    lVal: conversion as i32,
                },
            }),
        };
        let value = windows::Win32::System::Variant::VARIANT { Anonymous: value };
        if let Some(compartment) = self.compartment.borrow().as_ref() {
            unsafe { compartment.SetValue(self.thread_id.get(), &value)? };
        }
        self.mode.set(next);
        self.generation.set(self.generation.get().wrapping_add(1));
        self.notify_item_updated();
        Ok(())
    }
}

fn compartment_value(compartment: &ITfCompartment) -> Option<i32> {
    let value = unsafe { compartment.GetValue().ok()? };
    (value.vt() == VT_I4)
        .then(|| i32::try_from(&value).ok())
        .flatten()
}

#[implement(ITfLangBarItemButton, ITfSource)]
pub(crate) struct LanguageBarItem {
    pub(crate) state: Rc<LanguageBarState>,
    pub(super) _lifetime: ObjectLifetime,
}

fn load_mode_icon(
    mode: InputMode,
) -> windows::core::Result<windows::Win32::UI::WindowsAndMessaging::HICON> {
    let module = super::current_module_path()
        .ok_or_else(|| windows::core::Error::from_hresult(windows::Win32::Foundation::E_FAIL))?;
    let file = module.with_file_name("assets").join(match mode {
        InputMode::Chinese => "yivacy-zh.ico",
        InputMode::English => "yivacy-en.ico",
    });
    let path: Vec<u16> = file
        .to_string_lossy()
        .encode_utf16()
        .chain(Some(0))
        .collect();
    let handle = unsafe {
        windows::Win32::UI::WindowsAndMessaging::LoadImageW(
            None,
            PCWSTR(path.as_ptr()),
            windows::Win32::UI::WindowsAndMessaging::IMAGE_ICON,
            0,
            0,
            windows::Win32::UI::WindowsAndMessaging::LR_LOADFROMFILE
                | windows::Win32::UI::WindowsAndMessaging::LR_DEFAULTSIZE,
        )?
    };
    Ok(windows::Win32::UI::WindowsAndMessaging::HICON(handle.0))
}

impl ITfLangBarItem_Impl for LanguageBarItem_Impl {
    fn GetInfo(&self, info: *mut TF_LANGBARITEMINFO) -> windows::core::Result<()> {
        if info.is_null() {
            return Err(E_POINTER.into());
        }
        let mut value = TF_LANGBARITEMINFO {
            clsidService: CLSID_YIVACY_IME,
            guidItem: GUID_LBI_INPUTMODE,
            dwStyle: TF_LBI_TEXT
                | TF_LBI_TOOLTIP
                | TF_LBI_STYLE_BTN_BUTTON
                | TF_LBI_STYLE_SHOWNINTRAY,
            ..Default::default()
        };
        let description: Vec<u16> = "Yivacy 中英文输入模式".encode_utf16().collect();
        for (slot, unit) in value.szDescription.iter_mut().zip(description) {
            *slot = unit;
        }
        unsafe { *info = value };
        Ok(())
    }
    fn GetStatus(&self) -> windows::core::Result<u32> {
        Ok(if self.state.mode() == InputMode::Chinese {
            TF_LBI_STATUS_BTN_TOGGLED
        } else {
            0
        })
    }
    fn Show(&self, _show: windows::core::BOOL) -> windows::core::Result<()> {
        Ok(())
    }
    fn GetTooltipString(&self) -> windows::core::Result<BSTR> {
        Ok(BSTR::from(match self.state.mode() {
            InputMode::Chinese => "Yivacy 中文输入（左键切换，右键打开设置）",
            InputMode::English => "Yivacy 英文输入（左键切换，右键打开设置）",
        }))
    }
}

impl ITfLangBarItemButton_Impl for LanguageBarItem_Impl {
    fn OnClick(
        &self,
        click: windows::Win32::UI::TextServices::TfLBIClick,
        _point: &windows::Win32::Foundation::POINT,
        _area: *const RECT,
    ) -> windows::core::Result<()> {
        if click.0 == TF_LBI_CLK_RIGHT.0 {
            request_settings_window();
        } else if click.0 == TF_LBI_CLK_LEFT.0 {
            if let Err(error) = self.state.toggle() {
                tsf_debug(&format!("language bar mode toggle failed: {error}"));
            }
        }
        Ok(())
    }
    fn InitMenu(&self, _menu: Ref<ITfMenu>) -> windows::core::Result<()> {
        Ok(())
    }
    fn OnMenuSelect(&self, _id: u32) -> windows::core::Result<()> {
        Ok(())
    }
    fn GetIcon(&self) -> windows::core::Result<windows::Win32::UI::WindowsAndMessaging::HICON> {
        load_mode_icon(self.state.mode())
    }
    fn GetText(&self) -> windows::core::Result<BSTR> {
        Ok(BSTR::from(if self.state.mode() == InputMode::Chinese {
            "中"
        } else {
            "EN"
        }))
    }
}

impl ITfSource_Impl for LanguageBarItem_Impl {
    fn AdviseSink(&self, riid: *const GUID, punk: Ref<IUnknown>) -> windows::core::Result<u32> {
        if riid.is_null() || unsafe { *riid } != ITfLangBarItemSink::IID {
            return Err(E_NOINTERFACE.into());
        }
        self.state
            .sink
            .borrow_mut()
            .replace(punk.ok()?.clone().cast()?);
        Ok(1)
    }
    fn UnadviseSink(&self, cookie: u32) -> windows::core::Result<()> {
        if cookie == 1 {
            self.state.sink.borrow_mut().take();
            Ok(())
        } else {
            Err(E_INVALIDARG.into())
        }
    }
}

#[cfg(test)]
mod tests {
    include!("tests.rs");
    yivacy_tests!(language_bar);
}

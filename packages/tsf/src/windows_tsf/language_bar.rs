use super::{
    request_settings_window, tsf_debug, variant_i4, ObjectLifetime, SharedState, CLSID_YIVACY_IME,
};
use crate::wide;
use std::cell::{Cell, RefCell};
use std::rc::{Rc, Weak};
use windows::core::{implement, IUnknown, Interface, Ref, BSTR, GUID, PCWSTR};
use windows::Win32::Foundation::{E_FAIL, E_INVALIDARG, E_NOINTERFACE, E_POINTER, RECT};
use windows::Win32::System::Variant::VT_I4;
use windows::Win32::UI::TextServices::{
    ITfCompartment, ITfCompartmentEventSink, ITfCompartmentEventSink_Impl, ITfLangBarItem,
    ITfLangBarItemButton, ITfLangBarItemButton_Impl, ITfLangBarItemMgr, ITfLangBarItemSink,
    ITfLangBarItem_Impl, ITfMenu, ITfSource, ITfSource_Impl,
    GUID_COMPARTMENT_KEYBOARD_INPUTMODE_CONVERSION, GUID_COMPARTMENT_KEYBOARD_OPENCLOSE,
    GUID_LBI_INPUTMODE, TF_CONVERSIONMODE_ALPHANUMERIC, TF_CONVERSIONMODE_NATIVE,
    TF_LANGBARITEMINFO, TF_LBI_CLK_LEFT, TF_LBI_CLK_RIGHT, TF_LBI_ICON, TF_LBI_STATUS,
    TF_LBI_STATUS_BTN_TOGGLED, TF_LBI_STYLE_BTN_BUTTON, TF_LBI_STYLE_SHOWNINTRAY, TF_LBI_TEXT,
    TF_LBI_TOOLTIP,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CopyIcon, DestroyIcon, LoadImageW, HICON, IMAGE_ICON, LR_DEFAULTSIZE, LR_LOADFROMFILE,
};
use yivacy_ipc::engine::InputMode;

/// RAII handle for one `ITfCompartmentEventSink` subscription.
pub(super) struct CompartmentSubscription {
    source: ITfSource,
    cookie: u32,
}

impl Drop for CompartmentSubscription {
    fn drop(&mut self) {
        // SAFETY: `source` and `cookie` came from a successful `AdviseSink` on this thread.
        let _ = unsafe { self.source.UnadviseSink(self.cookie) };
    }
}

#[implement(ITfCompartmentEventSink)]
struct CompartmentEventSink {
    on_change: Box<dyn Fn(GUID)>,
    _lifetime: ObjectLifetime,
}

impl ITfCompartmentEventSink_Impl for CompartmentEventSink_Impl {
    fn OnChange(&self, rguid: *const GUID) -> windows::core::Result<()> {
        if !rguid.is_null() {
            // SAFETY: TSF passes a valid `GUID` pointer for `OnChange`.
            (self.on_change)(unsafe { *rguid });
        }
        Ok(())
    }
}

pub(super) fn advise_compartment_sink(
    compartment: &ITfCompartment,
    on_change: impl Fn(GUID) + 'static,
) -> windows::core::Result<CompartmentSubscription> {
    let source: ITfSource = compartment.cast()?;
    let sink: ITfCompartmentEventSink = CompartmentEventSink {
        on_change: Box::new(on_change),
        _lifetime: ObjectLifetime::new(),
    }
    .into();
    let unknown: IUnknown = sink.cast()?;
    // SAFETY: `ITfCompartmentEventSink::IID` matches `unknown` and the COM thread owns `source`.
    let cookie = unsafe { source.AdviseSink(&ITfCompartmentEventSink::IID, &unknown) }?;
    Ok(CompartmentSubscription { source, cookie })
}

struct CachedIcon(HICON);

impl Drop for CachedIcon {
    fn drop(&mut self) {
        if !self.0.is_invalid() {
            // SAFETY: `self.0` is an owned icon handle created by `LoadImageW`.
            let _ = unsafe { DestroyIcon(self.0) };
        }
    }
}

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
    event_driven: Cell<bool>,
    // Drop subscriptions before releasing the compartments they advise.
    subscriptions: RefCell<Vec<CompartmentSubscription>>,
    compartment: RefCell<Option<ITfCompartment>>,
    open_compartment: RefCell<Option<ITfCompartment>>,
    sink: RefCell<Option<ITfLangBarItemSink>>,
    icons: RefCell<[Option<CachedIcon>; 2]>,
}

impl Default for LanguageBarState {
    fn default() -> Self {
        Self {
            mode: Cell::new(InputMode::Chinese),
            input_open: Cell::new(true),
            generation: Cell::new(0),
            thread_id: Cell::new(0),
            event_driven: Cell::new(false),
            subscriptions: RefCell::new(Vec::new()),
            compartment: RefCell::new(None),
            open_compartment: RefCell::new(None),
            sink: RefCell::new(None),
            icons: RefCell::new([None, None]),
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
    pub(crate) fn is_event_driven(&self) -> bool {
        self.event_driven.get()
    }

    pub(super) fn reset(
        self: &Rc<Self>,
        thread_id: u32,
        compartment: ITfCompartment,
        open_compartment: ITfCompartment,
        shared_state: Weak<SharedState>,
    ) {
        self.subscriptions.borrow_mut().clear();
        self.event_driven.set(false);
        self.thread_id.set(thread_id);

        let mut subs = Vec::with_capacity(2);
        let mut all_advised = true;
        for target in [&compartment, &open_compartment] {
            let mode_weak = Rc::downgrade(self);
            let shared_weak = shared_state.clone();
            match advise_compartment_sink(target, move |guid| {
                let Some(mode_state) = mode_weak.upgrade() else {
                    return;
                };
                mode_state.on_compartment_changed(guid);
                if let Some(shared) = shared_weak.upgrade() {
                    if !shared.busy.get() {
                        shared.reconcile_input_mode();
                    }
                }
            }) {
                Ok(sub) => subs.push(sub),
                Err(error) => {
                    tsf_debug!("language bar compartment sink failed: {error}");
                    all_advised = false;
                }
            }
        }

        self.compartment.borrow_mut().replace(compartment);
        self.open_compartment.borrow_mut().replace(open_compartment);
        if all_advised {
            *self.subscriptions.borrow_mut() = subs;
            self.event_driven.set(true);
        } else {
            drop(subs);
        }

        self.mode.set(InputMode::Chinese);
        self.input_open.set(true);
        self.generation.set(self.generation.get().wrapping_add(1));
        self.refresh();
    }

    fn on_compartment_changed(&self, guid: GUID) {
        let (conversion, open) = if guid == GUID_COMPARTMENT_KEYBOARD_INPUTMODE_CONVERSION {
            (
                self.compartment
                    .borrow()
                    .as_ref()
                    .and_then(compartment_value),
                None,
            )
        } else if guid == GUID_COMPARTMENT_KEYBOARD_OPENCLOSE {
            (
                None,
                self.open_compartment
                    .borrow()
                    .as_ref()
                    .and_then(compartment_value),
            )
        } else {
            self.refresh();
            return;
        };
        if self.update_from_values(conversion, open) {
            self.notify_item_updated();
        }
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
        let sink = self.sink.borrow().clone();
        if let Some(sink) = sink {
            if let Err(error) = unsafe { sink.OnUpdate(TF_LBI_STATUS | TF_LBI_ICON) } {
                tsf_debug!("language bar mode update failed: {error}");
            }
        }
    }

    pub(crate) fn clear(&self) {
        self.subscriptions.borrow_mut().clear();
        self.event_driven.set(false);
        self.thread_id.set(0);
        self.compartment.borrow_mut().take();
        self.open_compartment.borrow_mut().take();
        self.sink.borrow_mut().take();
        *self.icons.borrow_mut() = [None, None];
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
        let value = variant_i4(conversion as i32);
        let compartment = self.compartment.borrow().clone();
        if let Some(compartment) = compartment {
            unsafe { compartment.SetValue(self.thread_id.get(), &value)? };
        }
        if self.update_from_values(Some(conversion as i32), None) {
            self.notify_item_updated();
        }
        Ok(())
    }

    fn icon_for_mode(&self, mode: InputMode) -> windows::core::Result<HICON> {
        let index = match mode {
            InputMode::Chinese => 0,
            InputMode::English => 1,
        };
        if let Some(cached) = self.icons.borrow()[index].as_ref() {
            // SAFETY: `cached.0` is a valid HICON owned by `LanguageBarState`.
            return unsafe { CopyIcon(cached.0) };
        }
        let loaded = CachedIcon(load_mode_icon(mode)?);
        // SAFETY: `loaded.0` was just returned by `LoadImageW`.
        let copy = unsafe { CopyIcon(loaded.0) }?;
        self.icons.borrow_mut()[index] = Some(loaded);
        Ok(copy)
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

fn load_mode_icon(mode: InputMode) -> windows::core::Result<HICON> {
    let module =
        super::current_module_path().ok_or_else(|| windows::core::Error::from_hresult(E_FAIL))?;
    let file = module.with_file_name("assets").join(match mode {
        InputMode::Chinese => "yivacy-zh.ico",
        InputMode::English => "yivacy-en.ico",
    });
    let path = wide(&file.to_string_lossy());
    // SAFETY: `path` is NUL-terminated for the duration of `LoadImageW`.
    let handle = unsafe {
        LoadImageW(
            None,
            PCWSTR(path.as_ptr()),
            IMAGE_ICON,
            0,
            0,
            LR_LOADFROMFILE | LR_DEFAULTSIZE,
        )?
    };
    Ok(HICON(handle.0))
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
                tsf_debug!("language bar mode toggle failed: {error}");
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
    fn GetIcon(&self) -> windows::core::Result<HICON> {
        self.state.icon_for_mode(self.state.mode())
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

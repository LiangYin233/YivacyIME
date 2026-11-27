use super::{
    guard_com, request_settings_window, tsf_debug, variant_i4, ObjectLifetime, SharedState,
    CLSID_YIVACY_IME,
};
use std::cell::{Cell, RefCell};
use std::rc::{Rc, Weak};
use windows::core::{implement, IUnknown, Interface, Ref, BSTR, GUID};
use windows::Win32::Foundation::{E_FAIL, E_INVALIDARG, E_NOINTERFACE, E_POINTER, RECT};
use windows::Win32::System::Variant::VT_I4;
use windows::Win32::UI::TextServices::{
    ITfCompartment, ITfCompartmentEventSink, ITfCompartmentEventSink_Impl, ITfLangBarItem,
    ITfLangBarItemButton, ITfLangBarItemButton_Impl, ITfLangBarItemMgr, ITfLangBarItemSink,
    ITfLangBarItem_Impl, ITfMenu, ITfSource, ITfSource_Impl,
    GUID_COMPARTMENT_KEYBOARD_INPUTMODE_CONVERSION, GUID_COMPARTMENT_KEYBOARD_OPENCLOSE,
    GUID_LBI_INPUTMODE, TF_CONVERSIONMODE_NATIVE, TF_LANGBARITEMINFO, TF_LBI_CLK_LEFT,
    TF_LBI_CLK_RIGHT, TF_LBI_ICON, TF_LBI_STATUS, TF_LBI_STYLE_BTN_BUTTON,
    TF_LBI_STYLE_SHOWNINTRAY,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CopyIcon, CreateIconFromResourceEx, DestroyIcon, GetSystemMetrics, HICON, LR_DEFAULTCOLOR,
    SM_CXSMICON,
};
use yivacy_ipc::engine::InputMode;

const ICON_ZH_BYTES: &[u8] = include_bytes!("../../../../assets/yivacy-zh.ico");
const ICON_EN_BYTES: &[u8] = include_bytes!("../../../../assets/yivacy-en.ico");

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
        guard_com("CompartmentEventSink::OnChange", || {
            if !rguid.is_null() {
                // SAFETY: TSF passes a valid `GUID` pointer for `OnChange`.
                (self.on_change)(unsafe { *rguid });
            }
            Ok(())
        })
    }
}

fn advise_compartment_sink(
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

pub(super) fn compartment_value(compartment: &ITfCompartment) -> Option<i32> {
    let value = unsafe { compartment.GetValue().ok()? };
    (value.vt() == VT_I4)
        .then(|| i32::try_from(&value).ok())
        .flatten()
}

/// Watches `N` integer TSF compartments via sink events with polling fallback.
pub(super) struct CompartmentWatch<const N: usize> {
    // Drop subscriptions before releasing the compartments they advise.
    subscriptions: Vec<CompartmentSubscription>,
    compartments: [Option<ITfCompartment>; N],
    guids: [GUID; N],
    values: [Option<i32>; N],
    event_driven: bool,
}

impl<const N: usize> CompartmentWatch<N> {
    pub(super) fn new(guids: [GUID; N]) -> Self {
        Self {
            subscriptions: Vec::new(),
            compartments: [const { None }; N],
            guids,
            values: [None; N],
            event_driven: false,
        }
    }

    pub(super) fn attach_compartments(
        &mut self,
        compartments: [Option<ITfCompartment>; N],
        on_change: impl Fn(GUID) + Clone + 'static,
    ) {
        self.subscriptions.clear();
        let mut subscriptions = Vec::with_capacity(N);
        let mut event_driven = true;
        for (i, compartment) in compartments.iter().enumerate() {
            self.values[i] = compartment.as_ref().and_then(compartment_value);
            if let Some(compartment) = compartment {
                match advise_compartment_sink(compartment, on_change.clone()) {
                    Ok(sub) => subscriptions.push(sub),
                    Err(error) => {
                        tsf_debug!("compartment sink advise failed: {error}");
                        event_driven = false;
                    }
                }
            }
        }
        self.compartments = compartments;
        self.event_driven = event_driven;
        if event_driven {
            self.subscriptions = subscriptions;
        }
    }

    pub(super) fn prepare_refresh(&self, guid: Option<GUID>) -> CompartmentRefresh<N> {
        match guid.and_then(|target| self.guids.iter().position(|candidate| *candidate == target)) {
            Some(index) => CompartmentRefresh::Single(index, self.compartments[index].clone()),
            None => CompartmentRefresh::All(self.compartments.clone()),
        }
    }

    pub(super) fn apply_refresh(&mut self, values: CompartmentValues<N>) {
        match values {
            CompartmentValues::Single(index, value) => self.values[index] = value,
            CompartmentValues::All(values) => self.values = values,
        }
    }

    pub(super) fn value(&self, index: usize) -> Option<i32> {
        self.values[index]
    }

    pub(super) fn is_event_driven(&self) -> bool {
        self.event_driven
    }

    pub(super) fn compartment(&self, index: usize) -> Option<ITfCompartment> {
        self.compartments[index].clone()
    }

    pub(super) fn set_cached_value(&mut self, index: usize, value: i32) {
        self.values[index] = Some(value);
    }
}

pub(super) enum CompartmentRefresh<const N: usize> {
    Single(usize, Option<ITfCompartment>),
    All([Option<ITfCompartment>; N]),
}

impl<const N: usize> CompartmentRefresh<N> {
    pub(super) fn read(self) -> CompartmentValues<N> {
        match self {
            Self::Single(index, compartment) => {
                CompartmentValues::Single(index, compartment.as_ref().and_then(compartment_value))
            }
            Self::All(compartments) => CompartmentValues::All(
                compartments.map(|item| item.as_ref().and_then(compartment_value)),
            ),
        }
    }
}

pub(super) enum CompartmentValues<const N: usize> {
    Single(usize, Option<i32>),
    All([Option<i32>; N]),
}

struct CachedIcon(HICON);

impl Drop for CachedIcon {
    fn drop(&mut self) {
        if !self.0.is_invalid() {
            // SAFETY: `self.0` is an owned icon handle created by `CreateIconFromResourceEx`.
            let _ = unsafe { DestroyIcon(self.0) };
        }
    }
}

#[derive(Clone)]
pub(crate) struct LanguageBarRegistration {
    pub(crate) manager: ITfLangBarItemMgr,
    pub(crate) item: ITfLangBarItem,
}

const LANGUAGE_BAR_COMPARTMENTS: [GUID; 2] = [
    GUID_COMPARTMENT_KEYBOARD_INPUTMODE_CONVERSION,
    GUID_COMPARTMENT_KEYBOARD_OPENCLOSE,
];

pub(crate) struct LanguageBarState {
    mode: Cell<InputMode>,
    input_open: Cell<bool>,
    generation: Cell<u64>,
    thread_id: Cell<u32>,
    watch: RefCell<CompartmentWatch<2>>,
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
            watch: RefCell::new(CompartmentWatch::new(LANGUAGE_BAR_COMPARTMENTS)),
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
        self.watch.borrow().is_event_driven()
    }

    pub(super) fn reset(
        self: &Rc<Self>,
        thread_id: u32,
        compartment: ITfCompartment,
        open_compartment: ITfCompartment,
        shared_state: Weak<SharedState>,
    ) {
        super::replace_slot(
            &self.watch,
            CompartmentWatch::new(LANGUAGE_BAR_COMPARTMENTS),
        );
        self.thread_id.set(thread_id);
        let mode_weak = Rc::downgrade(self);
        let mut watch = CompartmentWatch::new(LANGUAGE_BAR_COMPARTMENTS);
        watch.attach_compartments([Some(compartment), Some(open_compartment)], move |guid| {
            let Some(mode_state) = mode_weak.upgrade() else {
                return;
            };
            mode_state.on_compartment_changed(guid);
            if let Some(shared) = shared_state.upgrade() {
                if !shared.busy.get() {
                    shared.reconcile_input_mode();
                }
            }
        });
        *self.watch.borrow_mut() = watch;
        self.mode.set(InputMode::Chinese);
        self.input_open.set(true);
        self.generation.set(self.generation.get().wrapping_add(1));
        self.sync_from_watch();
    }

    fn on_compartment_changed(&self, guid: GUID) {
        let refresh = self.watch.borrow().prepare_refresh(Some(guid));
        let values = refresh.read();
        self.watch.borrow_mut().apply_refresh(values);
        self.sync_from_watch();
    }

    /// Refreshes input state changed by the text host or another text service.
    pub(crate) fn refresh(&self) {
        let refresh = self.watch.borrow().prepare_refresh(None);
        let values = refresh.read();
        self.watch.borrow_mut().apply_refresh(values);
        self.sync_from_watch();
    }

    fn sync_from_watch(&self) {
        let (conversion, open) = {
            let watch = self.watch.borrow();
            (watch.value(0), watch.value(1))
        };
        let mode = conversion.map_or(self.mode.get(), |value| {
            if value & TF_CONVERSIONMODE_NATIVE as i32 != 0 {
                InputMode::Chinese
            } else {
                InputMode::English
            }
        });
        let input_open = open.map_or(self.input_open.get(), |value| value != 0);
        if mode != self.mode.get() || input_open != self.input_open.get() {
            self.mode.set(mode);
            self.input_open.set(input_open);
            self.generation.set(self.generation.get().wrapping_add(1));
            self.notify_item_updated();
        }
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
        super::replace_slot(
            &self.watch,
            CompartmentWatch::new(LANGUAGE_BAR_COMPARTMENTS),
        );
        self.thread_id.set(0);
        super::clear_slot(&self.sink);
        *self.icons.borrow_mut() = [None, None];
    }

    pub(crate) fn toggle(&self) -> windows::core::Result<()> {
        let (compartment, cached) = {
            let watch = self.watch.borrow();
            (watch.compartment(0), watch.value(0))
        };
        let native = TF_CONVERSIONMODE_NATIVE as i32;
        let current = compartment
            .as_ref()
            .and_then(compartment_value)
            .or(cached)
            .unwrap_or(native);
        let conversion = match self.mode() {
            InputMode::Chinese => current & !native,
            InputMode::English => current | native,
        };
        if let Some(compartment) = compartment {
            let variant = variant_i4(conversion);
            // Release `self.watch` before calling `SetValue` because TSF synchronously
            // notifies `ITfCompartmentEventSink::OnChange` on the same thread.
            unsafe { compartment.SetValue(self.thread_id.get(), &variant)? };
        }
        self.watch.borrow_mut().set_cached_value(0, conversion);
        self.sync_from_watch();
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
        // SAFETY: `loaded.0` was just returned by `CreateIconFromResourceEx`.
        let copy = unsafe { CopyIcon(loaded.0) }?;
        self.icons.borrow_mut()[index] = Some(loaded);
        Ok(copy)
    }
}

#[implement(ITfLangBarItemButton, ITfSource)]
pub(crate) struct LanguageBarItem {
    pub(crate) state: Rc<LanguageBarState>,
    pub(super) _lifetime: ObjectLifetime,
}

fn select_ico_frame(ico: &[u8], target_size: u32) -> Option<&[u8]> {
    if ico.len() < 6 {
        return None;
    }
    let reserved = u16::from_le_bytes([ico[0], ico[1]]);
    let icon_type = u16::from_le_bytes([ico[2], ico[3]]);
    let count = u16::from_le_bytes([ico[4], ico[5]]) as usize;
    if reserved != 0 || icon_type != 1 || count == 0 {
        return None;
    }
    let directory_end = 6usize.checked_add(count.checked_mul(16)?)?;
    if ico.len() < directory_end {
        return None;
    }
    type BestFrame<'a> = ((u32, std::cmp::Reverse<u16>), &'a [u8]);
    let mut best: Option<BestFrame<'_>> = None;
    for index in 0..count {
        let entry = &ico[6 + index * 16..6 + (index + 1) * 16];
        let width = match entry[0] {
            0 => 256u32,
            value => u32::from(value),
        };
        let height = match entry[1] {
            0 => 256u32,
            value => u32::from(value),
        };
        let frame_size = width.max(height);
        let bit_count = u16::from_le_bytes([entry[6], entry[7]]);
        let bytes_in_res = u32::from_le_bytes([entry[8], entry[9], entry[10], entry[11]]) as usize;
        let image_offset =
            u32::from_le_bytes([entry[12], entry[13], entry[14], entry[15]]) as usize;
        let Some(end) = image_offset.checked_add(bytes_in_res) else {
            continue;
        };
        if bytes_in_res == 0 || end > ico.len() {
            continue;
        }
        let rank = (
            frame_size.abs_diff(target_size),
            std::cmp::Reverse(bit_count),
        );
        if best.as_ref().is_none_or(|(best_rank, _)| rank < *best_rank) {
            best = Some((rank, &ico[image_offset..end]));
        }
    }
    best.map(|(_, bytes)| bytes)
}

fn load_mode_icon(mode: InputMode) -> windows::core::Result<HICON> {
    let bytes = match mode {
        InputMode::Chinese => ICON_ZH_BYTES,
        InputMode::English => ICON_EN_BYTES,
    };
    let size = unsafe { GetSystemMetrics(SM_CXSMICON) }.max(16);
    let frame = select_ico_frame(bytes, size as u32)
        .ok_or_else(|| windows::core::Error::from_hresult(E_FAIL))?;
    // SAFETY: `frame` is a valid ICO DIB/PNG image slice from the embedded asset.
    unsafe { CreateIconFromResourceEx(frame, true, 0x0003_0000, size, size, LR_DEFAULTCOLOR) }
}

impl ITfLangBarItem_Impl for LanguageBarItem_Impl {
    fn GetInfo(&self, info: *mut TF_LANGBARITEMINFO) -> windows::core::Result<()> {
        guard_com("LanguageBarItem::GetInfo", || {
            if info.is_null() {
                return Err(E_POINTER.into());
            }
            let mut value = TF_LANGBARITEMINFO {
                clsidService: CLSID_YIVACY_IME,
                guidItem: GUID_LBI_INPUTMODE,
                dwStyle: TF_LBI_STYLE_BTN_BUTTON | TF_LBI_STYLE_SHOWNINTRAY,
                ..Default::default()
            };
            let description: Vec<u16> = "Yivacy 中英文输入模式".encode_utf16().collect();
            for (slot, unit) in value.szDescription.iter_mut().zip(description) {
                *slot = unit;
            }
            unsafe { *info = value };
            Ok(())
        })
    }
    fn GetStatus(&self) -> windows::core::Result<u32> {
        guard_com("LanguageBarItem::GetStatus", || Ok(0))
    }
    fn Show(&self, _show: windows::core::BOOL) -> windows::core::Result<()> {
        guard_com("LanguageBarItem::Show", || {
            let sink = self.state.sink.borrow().clone();
            if let Some(sink) = sink {
                // SAFETY: `sink` was advised via `ITfSource::AdviseSink` on this STA thread.
                let _ = unsafe { sink.OnUpdate(TF_LBI_STATUS) };
            }
            Ok(())
        })
    }
    fn GetTooltipString(&self) -> windows::core::Result<BSTR> {
        guard_com("LanguageBarItem::GetTooltipString", || {
            Ok(BSTR::from(match self.state.mode() {
                InputMode::Chinese => "Yivacy 中文输入（左键切换，右键打开设置）",
                InputMode::English => "Yivacy 英文输入（左键切换，右键打开设置）",
            }))
        })
    }
}

impl ITfLangBarItemButton_Impl for LanguageBarItem_Impl {
    fn OnClick(
        &self,
        click: windows::Win32::UI::TextServices::TfLBIClick,
        _point: &windows::Win32::Foundation::POINT,
        _area: *const RECT,
    ) -> windows::core::Result<()> {
        guard_com("LanguageBarItem::OnClick", || {
            if click.0 == TF_LBI_CLK_RIGHT.0 {
                request_settings_window();
            } else if click.0 == TF_LBI_CLK_LEFT.0 {
                if let Err(error) = self.state.toggle() {
                    tsf_debug!("language bar mode toggle failed: {error}");
                }
            }
            Ok(())
        })
    }
    fn InitMenu(&self, _menu: Ref<ITfMenu>) -> windows::core::Result<()> {
        Ok(())
    }
    fn OnMenuSelect(&self, _id: u32) -> windows::core::Result<()> {
        Ok(())
    }
    fn GetIcon(&self) -> windows::core::Result<HICON> {
        guard_com("LanguageBarItem::GetIcon", || {
            self.state.icon_for_mode(self.state.mode())
        })
    }
    fn GetText(&self) -> windows::core::Result<BSTR> {
        guard_com("LanguageBarItem::GetText", || {
            Ok(BSTR::from(if self.state.mode() == InputMode::Chinese {
                "中"
            } else {
                "EN"
            }))
        })
    }
}

impl ITfSource_Impl for LanguageBarItem_Impl {
    fn AdviseSink(&self, riid: *const GUID, punk: Ref<IUnknown>) -> windows::core::Result<u32> {
        guard_com("LanguageBarItem::AdviseSink", || {
            if riid.is_null() || unsafe { *riid } != ITfLangBarItemSink::IID {
                return Err(E_NOINTERFACE.into());
            }
            let sink: ITfLangBarItemSink = punk.ok()?.clone().cast()?;
            super::replace_slot(&self.state.sink, Some(sink));
            Ok(1)
        })
    }
    fn UnadviseSink(&self, cookie: u32) -> windows::core::Result<()> {
        guard_com("LanguageBarItem::UnadviseSink", || {
            if cookie == 1 {
                super::clear_slot(&self.state.sink);
                Ok(())
            } else {
                Err(E_INVALIDARG.into())
            }
        })
    }
}

#[cfg(test)]
mod tests {
    include!("tests.rs");
    yivacy_tests!(language_bar);
}

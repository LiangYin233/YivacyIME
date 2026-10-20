use super::*;
use windows::Win32::System::Variant::VT_I4;
use windows::Win32::UI::TextServices::{
    GUID_COMPARTMENT_EMPTYCONTEXT, GUID_COMPARTMENT_KEYBOARD_DISABLED,
};

pub(super) fn is_disabled(context: &ITfContext) -> bool {
    context
        .cast::<ITfCompartmentMgr>()
        .is_ok_and(|manager| compartments_disable_input(&manager))
}

fn compartments_disable_input(manager: &ITfCompartmentMgr) -> bool {
    [
        GUID_COMPARTMENT_KEYBOARD_DISABLED,
        GUID_COMPARTMENT_EMPTYCONTEXT,
    ]
    .iter()
    .any(|guid| {
        let value = unsafe {
            manager
                .GetCompartment(guid)
                .and_then(|item| item.GetValue())
        };
        // Missing/unset compartments are normal in desktop editors.
        value.is_ok_and(|value| {
            value.vt() == VT_I4 && i32::try_from(&value).is_ok_and(|value| value != 0)
        })
    })
}

#[cfg(test)]
mod tests {
    include!("../tests.rs");
    yivacy_tests!(input_context);
}

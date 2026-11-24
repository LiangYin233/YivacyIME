//! Stable virtual-key values and PC scan codes used by the key-routing contract.

/// Supplies the shared virtual-key definitions to declarations and SDK checks.
#[macro_export]
macro_rules! with_virtual_keys {
    ($callback:ident) => {
        $callback! {
            VK_BACK = 0x08;
            VK_TAB = 0x09;
            VK_RETURN = 0x0d;
            VK_SHIFT = 0x10;
            VK_CONTROL = 0x11;
            VK_MENU = 0x12;
            VK_CAPITAL = 0x14;
            VK_ESCAPE = 0x1b;
            VK_SPACE = 0x20;
            VK_PRIOR = 0x21;
            VK_NEXT = 0x22;
            VK_END = 0x23;
            VK_HOME = 0x24;
            VK_LEFT = 0x25;
            VK_UP = 0x26;
            VK_RIGHT = 0x27;
            VK_DOWN = 0x28;
            VK_SNAPSHOT = 0x2c;
            VK_INSERT = 0x2d;
            VK_DELETE = 0x2e;
            VK_0 = 0x30;
            VK_1 = 0x31;
            VK_2 = 0x32;
            VK_3 = 0x33;
            VK_4 = 0x34;
            VK_5 = 0x35;
            VK_6 = 0x36;
            VK_7 = 0x37;
            VK_8 = 0x38;
            VK_9 = 0x39;
            VK_A = 0x41;
            VK_B = 0x42;
            VK_C = 0x43;
            VK_D = 0x44;
            VK_E = 0x45;
            VK_I = 0x49;
            VK_Z = 0x5a;
            VK_LWIN = 0x5b;
            VK_RWIN = 0x5c;
            VK_NUMPAD0 = 0x60;
            VK_NUMPAD1 = 0x61;
            VK_NUMPAD2 = 0x62;
            VK_NUMPAD3 = 0x63;
            VK_NUMPAD4 = 0x64;
            VK_NUMPAD5 = 0x65;
            VK_NUMPAD6 = 0x66;
            VK_NUMPAD7 = 0x67;
            VK_NUMPAD8 = 0x68;
            VK_NUMPAD9 = 0x69;
            VK_SUBTRACT = 0x6d;
            VK_DECIMAL = 0x6e;
            VK_DIVIDE = 0x6f;
            VK_F1 = 0x70;
            VK_F2 = 0x71;
            VK_F12 = 0x7b;
            VK_F13 = 0x7c;
            VK_F24 = 0x87;
            VK_LSHIFT = 0xa0;
            VK_RSHIFT = 0xa1;
            VK_LCONTROL = 0xa2;
            VK_RCONTROL = 0xa3;
            VK_LMENU = 0xa4;
            VK_RMENU = 0xa5;
            VK_OEM_1 = 0xba;
            VK_OEM_PLUS = 0xbb;
            VK_OEM_COMMA = 0xbc;
            VK_OEM_MINUS = 0xbd;
            VK_OEM_PERIOD = 0xbe;
            VK_OEM_2 = 0xbf;
            VK_OEM_3 = 0xc0;
            VK_OEM_4 = 0xdb;
            VK_OEM_5 = 0xdc;
            VK_OEM_6 = 0xdd;
            VK_OEM_7 = 0xde;
            VK_OEM_102 = 0xe2;
        }
    };
}

macro_rules! define_virtual_keys {
    ($($name:ident = $value:expr;)*) => {
        $(pub const $name: u16 = $value;)*

        /// Named values exported to the settings frontend.
        pub const VIRTUAL_KEYS: &[(&str, u16)] = &[$((stringify!($name), $name)),*];
    };
}

crate::with_virtual_keys!(define_virtual_keys);

// Set-1 scan bytes; the extended-key flag is carried separately.
pub const SC_LSHIFT: u16 = 0x2a;
pub const SC_RSHIFT: u16 = 0x36;
pub const SC_CONTROL: u16 = 0x1d;
pub const SC_ALT: u16 = 0x38;
pub const SC_COMMA: u16 = 0x33;

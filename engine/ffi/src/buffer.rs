//! Owned UTF-8 byte buffer handle shared across FFI endpoints.

/// Borrowed view of an opaque [`YivacyBuffer`].
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct YivacyBufferView {
    pub data: *const u8,
    pub len: usize,
}

/// Opaque handle owning a NUL-terminated UTF-8 byte buffer returned by the FFI.
pub struct YivacyBuffer {
    _bytes: Box<[u8]>,
    view: YivacyBufferView,
}

#[cfg(any(
    feature = "engine",
    feature = "user-learning",
    feature = "dict-compiler"
))]
pub(crate) fn make_utf8_buffer(mut bytes: Vec<u8>) -> YivacyBuffer {
    let len = bytes.len();
    bytes.push(0);
    let boxed = bytes.into_boxed_slice();
    let view = YivacyBufferView {
        data: boxed.as_ptr(),
        len,
    };
    YivacyBuffer {
        _bytes: boxed,
        view,
    }
}

crate::ffi_view!(
    /// Returns the borrowed view of a [`YivacyBuffer`].
    ///
    /// # Safety
    ///
    /// `handle` must be null or a valid [`YivacyBuffer`] pointer.
    yivacy_buffer_view(YivacyBuffer) -> YivacyBufferView
);

crate::ffi_destroy!(
    /// Destroys a [`YivacyBuffer`] handle.
    ///
    /// # Safety
    ///
    /// `handle` must be null or a unique [`YivacyBuffer`] pointer.
    yivacy_buffer_destroy(YivacyBuffer)
);

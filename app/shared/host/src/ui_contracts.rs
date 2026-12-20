//! Shared candidate UI metrics, limits, and dictionary upload bounds.

/// Horizontal transparent frame shadow padding on each side of `.candidate-frame`, in CSS px.
pub const CANDIDATE_SHADOW_PADDING_X_PX: u32 = 20;
/// Top transparent frame shadow padding of `.candidate-frame`, in CSS px.
pub const CANDIDATE_SHADOW_PADDING_TOP_PX: u32 = 18;
/// Bottom transparent frame shadow padding of `.candidate-frame`, in CSS px.
pub const CANDIDATE_SHADOW_PADDING_BOTTOM_PX: u32 = 28;
/// Transparent padding of the candidate menu frame on each side, in CSS px.
pub const MENU_FRAME_PADDING_PX: u32 = 8;
/// Narrowest horizontal candidate surface width, in CSS px.
pub const CANDIDATE_SURFACE_MIN_WIDTH_PX: u32 = 280;
/// Narrowest vertical candidate surface width, in CSS px.
pub const CANDIDATE_VERTICAL_SURFACE_MIN_WIDTH_PX: u32 = 160;
/// Minimum candidate surface height, in CSS px.
pub const CANDIDATE_SURFACE_MIN_HEIGHT_PX: u32 = 45;
/// Top padding inside `.candidate-surface`, in CSS px.
pub const CANDIDATE_SURFACE_PADDING_TOP_PX: u32 = 5;
/// Horizontal padding on each side inside `.candidate-surface`, in CSS px.
pub const CANDIDATE_SURFACE_PADDING_X_PX: u32 = 8;
/// Bottom padding inside `.candidate-surface`, in CSS px.
pub const CANDIDATE_SURFACE_PADDING_BOTTOM_PX: u32 = 6;
/// Border thickness on each side of `.candidate-surface`, in CSS px.
pub const CANDIDATE_SURFACE_BORDER_PX: u32 = 1;
/// Gap between the candidate list and the page controls in `.candidate-toolbar`, in CSS px.
pub const CANDIDATE_TOOLBAR_GAP_PX: u32 = 7;
/// Reserved width of `.candidate-page-controls` (two 20px buttons + 32px indicator), in CSS px.
pub const CANDIDATE_PAGE_CONTROLS_RESERVE_PX: u32 = 72;
/// Gap between adjacent candidate items along the layout axis, in CSS px.
pub const CANDIDATE_ROW_GAP_PX: u32 = 2;
/// Height of a single candidate row in the vertical layout, in CSS px.
pub const CANDIDATE_ROW_HEIGHT_PX: u32 = 32;
/// Height of the candidate paging controls, in CSS px.
pub const CANDIDATE_PAGE_CONTROLS_HEIGHT_PX: u32 = 24;
/// Maximum candidate window height in CSS px.
pub const CANDIDATE_WINDOW_MAX_HEIGHT_PX: u32 = 360;
pub const MIN_CANDIDATES_PER_PAGE: u8 = 1;
pub const MAX_CANDIDATES_PER_PAGE: u8 = 9;
pub const DEFAULT_CANDIDATES_PER_PAGE: u8 = 7;
pub const MAX_CANDIDATE_ANIMATION_MS: u16 = 2000;
pub const MAX_CANDIDATE_HIGHLIGHT_MS: u16 = 1000;
pub const DEFAULT_CANDIDATE_ENTER_MS: u16 = 100;
pub const DEFAULT_CANDIDATE_EXIT_MS: u16 = 100;
pub const DEFAULT_CANDIDATE_HIGHLIGHT_MS: u16 = 140;
pub const MAX_DICTIONARY_SOURCE_MIB: u64 = 64;
pub const MAX_DICTIONARY_SOURCE_BYTES: u64 = MAX_DICTIONARY_SOURCE_MIB * 1024 * 1024;

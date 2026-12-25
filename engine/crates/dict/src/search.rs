//! Spelling and pinyin-graph searches over the compiled indexes.

mod pinyin_graph;
mod spelling;

pub use pinyin_graph::{PinyinCodeMatch, PinyinGraphMatchCache};
pub use spelling::SpellingCodeMatch;

use std::cell::RefCell;

const MAX_RETAINED_SEEN: usize = 16_384;
const MAX_RETAINED_MATCHES: usize = 8_192;

fn with_scratch<T: Default + 'static, R>(
    slot: &'static std::thread::LocalKey<RefCell<T>>,
    retain: fn(&T) -> bool,
    f: impl FnOnce(&mut T) -> R,
) -> R {
    let mut scratch = slot.with(RefCell::take);
    let result = f(&mut scratch);
    if retain(&scratch) {
        slot.with(|cell| *cell.borrow_mut() = scratch);
    }
    result
}

#[cfg(test)]
mod tests {
    use crate::MemoryDictionary;
    include!("tests.rs");
    yivacy_tests!(search);
}

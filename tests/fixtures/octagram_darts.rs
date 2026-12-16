use std::collections::{BTreeMap, HashSet};

#[derive(Default)]
struct Trie {
    value: Option<u32>,
    children: BTreeMap<u8, Trie>,
}

impl Trie {
    fn insert(&mut self, key: &[u8], value: u32) {
        let mut cur = self;
        for &b in key {
            cur = cur.children.entry(b).or_default();
        }
        cur.value = Some(value);
    }
}

pub(crate) fn build_gram_bytes(entries: &[(&[u8], u32)]) -> Vec<u8> {
    let mut root = Trie::default();
    for (k, v) in entries {
        root.insert(k, *v);
    }
    let mut array = vec![0u32; 512];
    let mut used = HashSet::<u32>::from([0u32]);
    let mut used_bases = HashSet::<u32>::new();

    fn place(
        node: &Trie,
        node_idx: u32,
        label_bits: u32,
        array: &mut Vec<u32>,
        used: &mut HashSet<u32>,
        used_bases: &mut HashSet<u32>,
    ) {
        let has_leaf = node.value.is_some();
        let mut base = 1u32;
        loop {
            let off = node_idx ^ base;
            let off_ok = off < 512 || (off & 0xff) == 0;
            let leaf_ok = !has_leaf || !used.contains(&base);
            let base_ok = !used_bases.contains(&base);
            let children_ok = node.children.keys().all(|&b| {
                let target = base ^ u32::from(b);
                target != 0 && !used.contains(&target) && !(has_leaf && target == base)
            });
            if off_ok && leaf_ok && base_ok && children_ok {
                break;
            }
            base += 1;
        }
        used_bases.insert(base);
        if let Some(val) = node.value {
            used.insert(base);
            let needed_leaf = base as usize + 1;
            if array.len() < needed_leaf {
                array.resize(needed_leaf, 0);
            }
            array[base as usize] = val | (1 << 31);
        }
        for &b in node.children.keys() {
            used.insert(base ^ u32::from(b));
        }
        let needed = used.iter().copied().max().unwrap_or(0).max(node_idx) as usize + 1;
        if array.len() < needed {
            array.resize(needed, 0);
        }
        let off = node_idx ^ base;
        let off_bits = if off < 512 {
            off << 10
        } else {
            ((off >> 8) << 10) | (1 << 9)
        };
        let leaf_flag = if has_leaf { 1 << 8 } else { 0 };
        array[node_idx as usize] = off_bits | leaf_flag | label_bits;
        for (&b, child) in &node.children {
            place(
                child,
                base ^ u32::from(b),
                u32::from(b),
                array,
                used,
                used_bases,
            );
        }
    }

    let mut root_base = 1u32;
    loop {
        let off_ok = root_base < 512 || (root_base & 0xff) == 0;
        if off_ok
            && root
                .children
                .keys()
                .all(|&b| (root_base ^ u32::from(b)) != 0)
        {
            break;
        }
        root_base += 1;
    }
    used_bases.insert(root_base);
    for &b in root.children.keys() {
        used.insert(root_base ^ u32::from(b));
    }
    let off_bits = if root_base < 512 {
        root_base << 10
    } else {
        ((root_base >> 8) << 10) | (1 << 9)
    };
    array[0] = off_bits;
    for (&b, child) in &root.children {
        place(
            child,
            root_base ^ u32::from(b),
            u32::from(b),
            &mut array,
            &mut used,
            &mut used_bases,
        );
    }
    let len = (used.iter().copied().max().unwrap_or(1) as usize + 1).max(2);
    array.truncate(len);

    let mut out = vec![0u8; 44];
    let format = b"Rime::Grammar/1.0";
    out[..format.len()].copy_from_slice(format);
    out[36..40].copy_from_slice(&(array.len() as u32).to_le_bytes());
    out[40..44].copy_from_slice(&4i32.to_le_bytes());
    for unit in array {
        out.extend_from_slice(&unit.to_le_bytes());
    }
    out
}

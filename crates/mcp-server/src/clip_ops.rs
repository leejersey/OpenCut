//! 片段级剪辑操作的唯一实现在 `opencut_core::clip_ops` / `edit`（手动剪辑经剪辑引擎 WebAssembly 调用同一份代码）。

pub use opencut_core::clip_ops::*;
pub use opencut_core::edit::{
    expand_linked_removal, partner_ids, remove_items, ripple_delete_items, split_linked, split_off,
};

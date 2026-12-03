pub mod expression;
pub mod motion;
pub mod render;
pub mod rig;

pub use motion::{
    XiaoyuController, XiaoyuFrame, XIAOYU_COMPACT_H, XIAOYU_COMPACT_REST_W,
    XIAOYU_COMPACT_UNIT_DIP, XIAOYU_EXPANDED_UNIT_DIP,
};
pub use render::XiaoyuRenderer;

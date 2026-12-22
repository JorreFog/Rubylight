//! The game instances' windows.
pub trait Desktop: Send {}
impl Desktop for super::desktop::Win32 {}

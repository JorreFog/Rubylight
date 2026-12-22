//! The file through which the host tells the games it started how fast they may draw. Both sides
//! map the same 16 bytes, so a new limit counts from the next frame.
//!
//! The host writes it in place and never makes it shorter: a game that has it mapped would crash.
pub const LENGTH: usize = 16;
/// The last digit is the layout's version.
const MAGIC: [u8; 8] = *b"RLLIMIT1";

/// The file for a limit in thousandths of a frame a second, 0 for none.
#[allow(dead_code, reason = "the host's side")]
pub fn contents(millihertz: u32) -> [u8; LENGTH] {
    let period = 1_000_000_000_000_u64
        .checked_div(u64::from(millihertz))
        .unwrap_or(0);
    let mut bytes = [0; LENGTH];
    bytes[..8].copy_from_slice(&MAGIC);
    bytes[8..].copy_from_slice(&period.to_ne_bytes());
    bytes
}
/// Whether the file starts as this version's does.
#[allow(dead_code, reason = "the game's side")]
pub fn is_ours(start: [u8; 8]) -> bool {
    start == MAGIC
}

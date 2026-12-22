//! Wall-clock time by the PC's time zone.

fn local(unix: i64) -> Option<libc::tm> {
    // SAFETY: `tm` is plain data and both pointers are to live locals.
    unsafe {
        let mut out: libc::tm = std::mem::zeroed();
        (!libc::localtime_r(&unix, &mut out).is_null()).then_some(out)
    }
}
/// The wall-clock time on this PC at `unix`, as Unix seconds as if that clock were UTC.
pub fn utc_to_local(unix: u64) -> Option<i64> {
    let unix = i64::try_from(unix).ok()?;
    Some(unix + local(unix)?.tm_gmtoff)
}
/// A wall-clock time on this PC (Unix seconds as if it were UTC) as Unix seconds.
pub fn local_to_utc(wall: i64) -> Option<i64> {
    let guess = wall - local(wall)?.tm_gmtoff;
    Some(wall - local(guess)?.tm_gmtoff)
}

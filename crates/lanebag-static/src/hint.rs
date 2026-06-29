/// Branch-prediction hint: tells the optimiser the given condition is almost
/// always `false`.
#[inline]
#[cold]
fn cold() {}

#[inline]
pub(crate) fn unlikely(b: bool) -> bool {
    if b {
        cold();
    }
    b
}

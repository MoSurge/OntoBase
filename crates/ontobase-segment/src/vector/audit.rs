//! Test instrumentation at the physical score, edge decode and raw value read sites.
use std::cell::Cell;

#[derive(Copy, Clone, Default, Debug)]
pub(super) struct Reads {
    pub codes: usize,
    pub centers: usize,
    pub edges: usize,
    pub raw: usize,
}
thread_local! {static READS:Cell<Reads>=Cell::default();}
fn update(f: impl FnOnce(&mut Reads)) {
    READS.with(|c| {
        let mut value = c.get();
        f(&mut value);
        c.set(value);
    })
}
pub(super) fn take() -> Reads {
    READS.with(Cell::take)
}
pub(super) fn code() {
    update(|v| v.codes += 1);
}
pub(super) fn center() {
    update(|v| v.centers += 1);
}
pub(super) fn edge() {
    update(|v| v.edges += 1);
}
pub(super) fn raw() {
    update(|v| v.raw += 1);
}

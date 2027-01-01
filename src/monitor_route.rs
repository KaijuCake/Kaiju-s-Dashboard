//! Ephemeral hardware-route evidence. Persisted monitor identity remains the
//! Windows device interface path; these adapter/target/handle fields are never
//! saved. They prevent attributing a delayed DDC response to a reused route.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd)]
pub(super) struct RouteSignature {
    pub(super) source: (i32, u32, u32),
    pub(super) target: (i32, u32, u32),
    pub(super) technology: i32,
    pub(super) available: bool,
}

#[derive(Clone, Debug, Eq, PartialEq, Ord, PartialOrd)]
pub(super) struct RouteIdentity {
    pub(super) id: String,
    pub(super) device_name: String,
    pub(super) route: RouteSignature,
    pub(super) logical_handle: Option<usize>,
    pub(super) internal: bool,
    pub(super) primary: bool,
}

pub(super) fn same_inventory<T: Ord>(before: &[T], after: &[T]) -> bool {
    if before.len() != after.len() {
        return false;
    }
    let mut before: Vec<_> = before.iter().collect();
    let mut after: Vec<_> = after.iter().collect();
    before.sort_unstable();
    after.sort_unstable();
    before == after
}

/// Never trim or replace characters inside a hardware identity: malformed
/// UTF-16 can otherwise collapse distinct devices into the same lossy key.
pub(super) fn wide_identity(buffer: &[u16]) -> Option<String> {
    let end = buffer.iter().position(|&unit| unit == 0)?;
    if end == 0 {
        return None;
    }
    let value = String::from_utf16(&buffer[..end]).ok()?;
    (!value.chars().any(char::is_control)).then_some(value)
}

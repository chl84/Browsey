use super::child;

pub(super) const HELPER_TEST: &str = "render_helper::tests::helper_process";
pub(super) const HELPER_ENV: &str = "BROWSEY_TEST_RENDER_HELPER";

/// Becomes the helper when the pool starts this test binary.
#[test]
fn helper_process() {
    if std::env::var_os(HELPER_ENV).is_some() {
        child::serve();
    }
}

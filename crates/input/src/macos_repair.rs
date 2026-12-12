/// Prepare the app before requesting Accessibility. Input Monitoring is a
/// separate permission and must never cause an Accessibility reset.
pub(super) fn prepare(
    force_resign: bool,
    is_trusted: impl Fn() -> bool,
    repair_bundle: impl FnOnce() -> Vec<&'static str>,
    reset_accessibility: impl FnOnce() -> bool,
) -> Vec<&'static str> {
    // Re-signing alone can invalidate a working grant, even before a TCC reset.
    if !force_resign || is_trusted() {
        return Vec::new();
    }

    let mut steps = repair_bundle();
    // System Settings may have granted access while the bundle was being signed.
    if !is_trusted() && reset_accessibility() {
        steps.push("已重置旧版 TCC 权限缓存");
    }
    steps
}

#[cfg(test)]
mod tests {
    use super::prepare;
    use std::cell::Cell;

    #[test]
    fn manual_and_startup_repair_preserve_existing_accessibility() {
        for force_resign in [true, false] {
            let steps = prepare(
                force_resign,
                || true,
                || panic!("must not modify a trusted app bundle"),
                || panic!("must not revoke a working grant"),
            );
            assert!(steps.is_empty());
        }
    }

    #[test]
    fn preserves_permission_granted_while_repairing_bundle() {
        let trusted = Cell::new(false);
        let steps = prepare(
            true,
            || trusted.get(),
            || {
                trusted.set(true);
                vec!["signed"]
            },
            || panic!("must not revoke a new grant"),
        );
        assert_eq!(steps, ["signed"]);
    }

    #[test]
    fn transient_denial_during_startup_cannot_change_signature_or_permissions() {
        let steps = prepare(
            false,
            || false,
            || panic!("startup cannot sign or change attributes"),
            || panic!("startup cannot reset TCC"),
        );
        assert!(steps.is_empty());
    }

    #[test]
    fn manual_repair_with_missing_accessibility_still_prepares_before_reset() {
        let repaired = Cell::new(false);
        let steps = prepare(
            true,
            || false,
            || {
                repaired.set(true);
                vec!["prepared"]
            },
            || repaired.get(),
        );
        assert_eq!(steps.len(), 2);
    }
}

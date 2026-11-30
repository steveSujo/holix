//! Pure store compatibility state machines and subspan containment invariants for Layer 1.

/// Action to take when opening an existing Holix store generation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CompatAction {
    Reuse,
    MigrateInPlace,
    CleanRebuild,
    IsolateDowngrade,
}

/// Action to take when opening `.holix/router.vdb` against the active embedder.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RouterAction {
    ReuseRouter,
    RebuildRouterOnly,
}

/// Directional store compatibility decision.
///
/// - `!complete` always yields `CleanRebuild` so half-built stores never attach.
/// - Any `stored_* > cur_*` always yields `IsolateDowngrade` so older binaries never wipe newer stores.
/// - `stored_epoch < cur_epoch || stored_slicer < cur_slicer` yields `CleanRebuild`.
/// - `stored_schema < cur_schema` (with matching epoch and slicer) yields `MigrateInPlace`.
pub const fn store_compat_decision(
    stored_epoch: u32,
    cur_epoch: u32,
    stored_schema: u32,
    cur_schema: u32,
    stored_slicer: u32,
    cur_slicer: u32,
    complete: bool,
) -> CompatAction {
    if !complete {
        return CompatAction::CleanRebuild;
    }
    if stored_epoch > cur_epoch || stored_schema > cur_schema || stored_slicer > cur_slicer {
        return CompatAction::IsolateDowngrade;
    }
    if stored_epoch < cur_epoch || stored_slicer < cur_slicer {
        return CompatAction::CleanRebuild;
    }
    if stored_schema < cur_schema {
        return CompatAction::MigrateInPlace;
    }
    CompatAction::Reuse
}

/// Decides whether `.holix/router.vdb` can be reused or must be rebuilt alone without touching `index.db`.
pub const fn router_compat_decision(
    stored_embedder_hash: u64,
    cur_embedder_hash: u64,
    stored_dim: u32,
    cur_dim: u32,
    router_complete: bool,
) -> RouterAction {
    if !router_complete || stored_embedder_hash != cur_embedder_hash || stored_dim != cur_dim {
        RouterAction::RebuildRouterOnly
    } else {
        RouterAction::ReuseRouter
    }
}

/// Checks that a signature subspan `sig_start..sig_end` is non-empty, contained inside
/// `decl_start..decl_end`, and that the full declaration span fits within `max_bytes`.
pub const fn subspan_within_parent(
    sig_start: u64,
    sig_end: u64,
    decl_start: u64,
    decl_end: u64,
    max_bytes: u64,
) -> bool {
    if sig_start > sig_end || decl_start > decl_end {
        return false;
    }
    if sig_start < decl_start || sig_end > decl_end {
        return false;
    }
    let decl_len = decl_end.saturating_sub(decl_start);
    decl_len <= max_bytes
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn store_and_router_compat_preserve_downgrades_and_subspan_bounds() {
        assert_eq!(
            store_compat_decision(1, 1, 1, 1, 1, 1, false),
            CompatAction::CleanRebuild
        );
        assert_eq!(
            store_compat_decision(2, 1, 1, 1, 1, 1, true),
            CompatAction::IsolateDowngrade
        );
        assert_eq!(
            store_compat_decision(1, 1, 2, 1, 1, 1, true),
            CompatAction::IsolateDowngrade
        );
        assert_eq!(
            store_compat_decision(1, 1, 1, 1, 2, 1, true),
            CompatAction::IsolateDowngrade
        );
        assert_eq!(
            store_compat_decision(1, 2, 1, 1, 1, 1, true),
            CompatAction::CleanRebuild
        );
        assert_eq!(
            store_compat_decision(1, 1, 1, 2, 1, 1, true),
            CompatAction::MigrateInPlace
        );
        assert_eq!(
            store_compat_decision(1, 1, 1, 1, 1, 1, true),
            CompatAction::Reuse
        );

        assert_eq!(
            router_compat_decision(11, 11, 64, 64, true),
            RouterAction::ReuseRouter
        );
        assert_eq!(
            router_compat_decision(11, 22, 64, 64, true),
            RouterAction::RebuildRouterOnly
        );
        assert_eq!(
            router_compat_decision(11, 11, 64, 256, true),
            RouterAction::RebuildRouterOnly
        );
        assert_eq!(
            router_compat_decision(11, 11, 64, 64, false),
            RouterAction::RebuildRouterOnly
        );

        let max_bytes = 4 * 1024 * 1024;
        assert!(subspan_within_parent(10, 40, 10, 200, max_bytes));
        assert!(!subspan_within_parent(5, 40, 10, 200, max_bytes));
        assert!(!subspan_within_parent(10, 205, 10, 200, max_bytes));
        assert!(!subspan_within_parent(0, 10, 0, max_bytes + 1, max_bytes));
    }
}

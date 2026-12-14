use super::*;

#[test]
fn cloning_facade_shares_storage_but_copying_handles_does_not_own_nodes() {
    let runtime = Runtime::new();
    let cloned = runtime.clone();
    let root = runtime.create_root().unwrap();
    let handle = stored_signal(&runtime, root, 7_u32);
    let copy = handle;
    assert_eq!(copy, handle);
    drop(runtime);
    assert_eq!(copy.validate(&cloned), Ok(()));
    assert_eq!(cloned.dispose(root), Ok(DisposeOutcome::Disposed));
    assert_eq!(copy.validate(&cloned), Err(RuntimeError::InvalidHandle));
}

#[test]
fn weak_facade_does_not_extend_runtime_lifetime() {
    let weak = {
        let runtime = Runtime::new();
        let weak = runtime.downgrade();
        assert!(weak.upgrade().is_some());
        weak
    };
    assert!(weak.upgrade().is_none());
}

#[test]
fn subtree_disposal_is_idempotent_and_preserves_other_roots() {
    let runtime = Runtime::new();
    let root = runtime.create_root().unwrap();
    let child = runtime.create_owner(root).unwrap();
    let grandchild = runtime.create_owner(child).unwrap();
    let sibling = runtime.create_owner(root).unwrap();
    let other_root = runtime.create_root().unwrap();
    let root_signal = stored_signal(&runtime, root, 1_u32);
    let child_signal = stored_signal(&runtime, child, 2_u32);
    let grandchild_signal = stored_signal(&runtime, grandchild, 3_u32);
    let sibling_signal = stored_signal(&runtime, sibling, 4_u32);
    assert_eq!(runtime.dispose(child), Ok(DisposeOutcome::Disposed));
    assert_eq!(runtime.dispose(child), Ok(DisposeOutcome::AlreadyDisposed));
    assert_eq!(
        child_signal.validate(&runtime),
        Err(RuntimeError::InvalidHandle)
    );
    assert_eq!(
        grandchild_signal.validate(&runtime),
        Err(RuntimeError::InvalidHandle)
    );
    assert_eq!(root_signal.validate(&runtime), Ok(()));
    assert_eq!(sibling_signal.validate(&runtime), Ok(()));
    assert_eq!(other_root.validate(&runtime), Ok(()));
    assert_eq!(runtime.owner_count(), 3);
    assert_eq!(runtime.node_count(), 2);
    // Sibling's parent back-index was repaired by swap_remove.
    runtime.dispose(sibling).unwrap();
    runtime.dispose(root).unwrap();
    assert_eq!(runtime.owner_count(), 1);
    assert_eq!(runtime.node_count(), 0);
    assert_eq!(other_root.validate(&runtime), Ok(()));
}

#[test]
fn effect_disposal_repairs_owner_node_back_index() {
    let runtime = Runtime::new();
    let root = runtime.create_root().unwrap();
    let first = stored_effect(&runtime, root);
    let second = stored_effect(&runtime, root);
    let third = stored_effect(&runtime, root);
    runtime.dispose(first).unwrap();
    runtime.dispose(third).unwrap();
    assert_eq!(second.validate(&runtime), Ok(()));
    assert_eq!(runtime.dispose(first), Ok(DisposeOutcome::AlreadyDisposed));
    runtime.dispose(root).unwrap();
    assert_eq!(runtime.node_count(), 0);
}

#[test]
fn shutdown_closes_all_roots_and_is_idempotent() {
    let runtime = Runtime::new();
    let first = runtime.create_root().unwrap();
    let second = runtime.create_root().unwrap();
    stored_signal(&runtime, first, 1_u32);
    stored_memo(&runtime, second);
    runtime.shutdown().unwrap();
    runtime.shutdown().unwrap();
    assert_eq!(runtime.node_count(), 0);
    assert_eq!(runtime.owner_count(), 0);
    assert_eq!(runtime.status(), RuntimeStatus::Closed);
    assert_eq!(runtime.create_root(), Err(RuntimeError::RuntimeClosed));
    assert_eq!(first.validate(&runtime), Err(RuntimeError::RuntimeClosed));
    assert_eq!(runtime.dispose(first), Ok(DisposeOutcome::AlreadyDisposed));
}

#[test]
fn scoped_callback_runs_without_internal_storage_borrow() {
    let runtime = Runtime::new();
    let root = runtime.create_root().unwrap();
    runtime
        .with_owner(root, |runtime| {
            let child = runtime.create_owner(root)?;
            assert_eq!(runtime.owner_depth(child)?, 1);
            Ok(())
        })
        .unwrap();
}

struct DropProbe {
    runtime: WeakRuntime,
    drops: Rc<Cell<usize>>,
}

impl Drop for DropProbe {
    fn drop(&mut self) {
        self.drops.set(self.drops.get() + 1);
        if let Some(runtime) = self.runtime.upgrade() {
            let error = match runtime.status() {
                RuntimeStatus::Healthy => RuntimeError::Reentrancy,
                RuntimeStatus::Poisoned => RuntimeError::Poisoned,
                RuntimeStatus::Closed => RuntimeError::RuntimeClosed,
            };
            assert_eq!(runtime.create_root(), Err(error));
        }
    }
}

#[test]
fn final_facade_release_drops_values_without_callbacks() {
    let drops = Rc::new(Cell::new(0));
    let weak = {
        let runtime = Runtime::new();
        let root = runtime.create_root().unwrap();
        let weak = runtime.downgrade();
        stored_signal(
            &runtime,
            root,
            DropProbe {
                runtime: weak.clone(),
                drops: drops.clone(),
            },
        );
        weak
    };
    assert_eq!(drops.get(), 1);
    assert!(weak.upgrade().is_none());
}

#[test]
fn deep_owner_tree_disposal_is_iterative() {
    let runtime = Runtime::new();
    let root = runtime.create_root().unwrap();
    let mut owner = root;
    for _ in 0..10_000 {
        owner = runtime.create_owner(owner).unwrap();
    }
    assert_eq!(runtime.owner_depth(owner), Ok(10_000));
    runtime.dispose(root).unwrap();
    assert_eq!(runtime.owner_count(), 0);
}

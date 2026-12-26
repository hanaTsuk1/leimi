use std::{
    collections::HashMap,
    hash::Hash,
    sync::{Arc, Mutex},
};

use bevy_ecs::world::World;
use leimi_reactivity::{EffectContext, ReadSignalHandle, SignalHandle, WorldReactivityExt};

use crate::{add_scope_cleanup, memo, with_current_builder};

struct SelectorState<K> {
    keys: HashMap<K, Vec<SignalHandle<bool>>>,
    last: Option<K>,
    needs_sync: bool,
}

impl<K> Default for SelectorState<K> {
    fn default() -> Self {
        Self {
            keys: HashMap::new(),
            last: None,
            needs_sync: false,
        }
    }
}

/// A keyed view over a selection signal.
///
/// The selection signal holds the same type as the keys passed to the selector.
/// A selection that can be cleared can use `Option<K>` as its type, in which
/// case keys are also `Option<K>`.
///
/// Each key requested through [`selected`](Self::selected) or
/// [`selected_for`](Self::selected_for) gets its own boolean signal. Changing
/// the selection only updates the signals for the old and new keys, so
/// computations that watch other keys are not woken.
///
/// A selector and its keys must be declared inside a view recipe, like
/// [`signal`](crate::signal) and [`memo`](crate::memo).
pub struct Selector<K> {
    selected: ReadSignalHandle<K>,
    state: Arc<Mutex<SelectorState<K>>>,
}

impl<K> Clone for Selector<K> {
    fn clone(&self) -> Self {
        Self {
            selected: self.selected.clone(),
            state: self.state.clone(),
        }
    }
}

impl<K> Selector<K> {
    fn new(selected: impl Into<ReadSignalHandle<K>>) -> Self {
        Self {
            selected: selected.into(),
            state: Arc::new(Mutex::new(SelectorState::default())),
        }
    }

    /// Returns the underlying selection signal.
    pub fn selection(&self) -> ReadSignalHandle<K> {
        self.selected.clone()
    }
}

impl<K> Selector<K>
where
    K: Eq + Hash + Clone + Send + Sync + 'static,
{
    /// Returns the boolean signal for `key`.
    ///
    /// The returned signal is initialised from the current selection and stays
    /// up to date as the selection changes.
    #[track_caller]
    pub fn selected(&self, key: K) -> ReadSignalHandle<bool> {
        self.declare(move |_world| key)
    }

    /// Returns the boolean signal for the key derived from an item signal.
    ///
    /// This is intended for keyed list rows, where the key is read from the
    /// row's item. The key is captured when the view is spawned, so the item's
    /// key must be stable for the lifetime of the row.
    #[track_caller]
    pub fn selected_for<T, F>(&self, item: &ReadSignalHandle<T>, key: F) -> ReadSignalHandle<bool>
    where
        T: 'static,
        F: Fn(&T) -> K + Send + Sync + 'static,
    {
        let item = item.clone();
        self.declare(move |world| {
            let item = item
                .peek(world)
                .expect("item signal is not available when declaring a selector key");
            key(item)
        })
    }

    fn declare(&self, key_at: impl FnOnce(&World) -> K + Send + 'static) -> ReadSignalHandle<bool> {
        let handle = SignalHandle::<bool>::new();
        let declared = handle.clone();
        let selected = self.selected.clone();
        let state = self.state.clone();

        with_current_builder(|builder| {
            builder.push_state_declaration(move |world, owner| {
                let key = key_at(world);
                let value = selected
                    .peek(world)
                    .is_some_and(|selection| selection == &key);
                let entity = world.spawn_signal(value, owner).id();
                declared.bind(entity);
                {
                    let mut selector_state = state.lock().unwrap();
                    selector_state
                        .keys
                        .entry(key.clone())
                        .or_default()
                        .push(declared.clone());
                    selector_state.needs_sync = true;
                }

                let cleanup_state = state.clone();
                add_scope_cleanup(
                    world,
                    owner,
                    Box::new(move |_world| {
                        let mut state = cleanup_state.lock().unwrap();
                        if let Some(handles) = state.keys.get_mut(&key) {
                            handles.retain(|handle| handle.try_get_entity() != Some(entity));
                            if handles.is_empty() {
                                state.keys.remove(&key);
                            }
                        }
                    }),
                );
            });
        });

        handle.read()
    }

    fn sync(&self, ctx: &mut EffectContext) {
        let next: K = self.selected.get(ctx).clone();
        let mut state = self.state.lock().unwrap();
        let previous = state.last.clone();
        state.last = Some(next.clone());

        if previous.is_none() || state.needs_sync {
            for (key, handles) in &state.keys {
                set_handles(ctx, handles, key == &next);
            }
            state.needs_sync = false;
        } else if let Some(previous) = previous {
            if previous == next {
                return;
            }
            if let Some(handles) = state.keys.get(&previous) {
                set_handles(ctx, handles, false);
            }
            if let Some(handles) = state.keys.get(&next) {
                set_handles(ctx, handles, true);
            }
        }
    }
}

fn set_handles(ctx: &mut EffectContext, handles: &[SignalHandle<bool>], value: bool) {
    for handle in handles {
        if let Some(entity) = handle.try_get_entity()
            && ctx.entity_exists(entity)
        {
            handle.set(ctx, |current| *current = value);
        }
    }
}

/// Creates a [`Selector`] over a selection signal.
///
/// The selector registers an internal computation that updates the per-key
/// signals when the selection changes. Create it inside a view recipe.
#[track_caller]
pub fn selector<K>(selected: impl Into<ReadSignalHandle<K>>) -> Selector<K>
where
    K: Eq + Hash + Clone + Send + Sync + 'static,
{
    let selector = Selector::new(selected);
    let updater = selector.clone();
    // A memo runs in `ApplyMemoSet`, so per-key signals are updated before
    // effects that depend on them execute.
    memo(move |mut ctx| {
        updater.sync(&mut ctx);
    });
    selector
}

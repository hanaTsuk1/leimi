use std::{
    collections::{HashMap, HashSet},
    hash::Hash,
    sync::Arc,
};

use bevy_ecs::{
    change_detection::Tick, entity::Entity, error::BevyError, hierarchy::Children, world::World,
};
use leimi_reactivity::{IntoSignal, ReadSignalHandle, Signal, SignalHandle};

use crate::view::{View, ViewDef, ViewInstance, link_root_to_owner};

/// A collection that can be iterated by shared reference.
///
/// Lists need to re-read their source on every change, so one-shot iterators
/// are not supported. Materialize such iterators into a `Vec` (or another
/// collection in this trait) inside a memo first.
pub trait ListCollection {
    type Item;

    fn items(&self) -> impl Iterator<Item = &Self::Item> + '_;
}

impl<C, T> ListCollection for C
where
    for<'a> &'a C: IntoIterator<Item = &'a T>,
{
    type Item = T;

    fn items(&self) -> impl Iterator<Item = &T> + '_ {
        self.into_iter()
    }
}

type KeyFn<T, K> = Arc<dyn Fn(&T) -> K + Send + Sync>;

/// A reactive collection plus a key function for keyed list rendering.
pub struct KeyedList<C: ListCollection, K> {
    source: ReadSignalHandle<C>,
    key: KeyFn<C::Item, K>,
}

/// Adds keyed list methods to reactive collection handles.
pub trait KeyedListExt {
    type Collection: ListCollection;

    /// Builds a keyed list source.
    ///
    /// The key function identifies items across updates. Items with the same
    /// key keep their mounted view and state; only their item signal is
    /// updated when the value changes.
    fn keyed<K, F>(&self, key: F) -> KeyedList<Self::Collection, K>
    where
        K: Eq + Hash + Clone + Send + Sync + 'static,
        <Self::Collection as ListCollection>::Item: Clone + PartialEq + Send + Sync + 'static,
        F: Fn(&<Self::Collection as ListCollection>::Item) -> K + Send + Sync + 'static;
}

impl<C> KeyedListExt for ReadSignalHandle<C>
where
    C: ListCollection + Send + Sync + 'static,
{
    type Collection = C;

    fn keyed<K, F>(&self, key: F) -> KeyedList<C, K>
    where
        K: Eq + Hash + Clone + Send + Sync + 'static,
        C::Item: Clone + PartialEq + Send + Sync + 'static,
        F: Fn(&C::Item) -> K + Send + Sync + 'static,
    {
        KeyedList {
            source: self.clone(),
            key: Arc::new(key),
        }
    }
}

impl<C> KeyedListExt for SignalHandle<C>
where
    C: ListCollection + Send + Sync + 'static,
{
    type Collection = C;

    fn keyed<K, F>(&self, key: F) -> KeyedList<C, K>
    where
        K: Eq + Hash + Clone + Send + Sync + 'static,
        C::Item: Clone + PartialEq + Send + Sync + 'static,
        F: Fn(&C::Item) -> K + Send + Sync + 'static,
    {
        KeyedList {
            source: self.read(),
            key: Arc::new(key),
        }
    }
}

pub(crate) trait ListSlotRuntime: Send + Sync {
    fn root_count(&self) -> usize;

    fn reconcile(
        &mut self,
        world: &mut World,
        owner: Entity,
        parent: Option<Entity>,
        start_index: usize,
        initial: &mut Option<Entity>,
    ) -> Result<(), BevyError>;
}

struct Entry<K> {
    key: K,
    instance: ViewInstance,
}

pub(crate) struct KeyedListDriver<C: ListCollection, K, F> {
    source: ReadSignalHandle<C>,
    key: KeyFn<C::Item, K>,
    item_view: F,
    entries: Vec<Entry<K>>,
    last_changed: Option<Tick>,
}

impl<C: ListCollection, K, F> KeyedListDriver<C, K, F> {
    pub(crate) fn new(list: KeyedList<C, K>, item_view: F) -> Self {
        Self {
            source: list.source,
            key: list.key,
            item_view,
            entries: Vec::new(),
            last_changed: None,
        }
    }
}

impl<C, K, F> ListSlotRuntime for KeyedListDriver<C, K, F>
where
    C: ListCollection + Send + Sync + 'static,
    C::Item: Clone + PartialEq + Send + Sync + 'static,
    K: Eq + Hash + Clone + Send + Sync + 'static,
    F: Fn(ReadSignalHandle<C::Item>) -> ViewDef + Send + Sync + 'static,
{
    fn root_count(&self) -> usize {
        self.entries.len()
    }

    fn reconcile(
        &mut self,
        world: &mut World,
        owner: Entity,
        parent: Option<Entity>,
        start_index: usize,
        initial: &mut Option<Entity>,
    ) -> Result<(), BevyError> {
        let this_run = world.change_tick();
        let (desired, changed_tick) = {
            let Some((collection, ticks)) = self.source.peek_with_change(world) else {
                return Ok(());
            };
            if let Some(last_changed) = self.last_changed
                && !ticks.is_changed(last_changed, this_run)
            {
                return Ok(());
            }

            let mut seen = HashSet::new();
            let mut desired = Vec::new();
            for item in collection.items() {
                let key = (self.key)(item);
                if !seen.insert(key.clone()) {
                    return Err("duplicate key in keyed list".into());
                }
                desired.push((key, item.clone()));
            }
            (desired, ticks.changed)
        };

        let desired_keys = desired
            .iter()
            .map(|(key, _)| key.clone())
            .collect::<HashSet<_>>();
        let mut old_entries = std::mem::take(&mut self.entries)
            .into_iter()
            .map(Some)
            .collect::<Vec<_>>();
        let mut index_by_key = HashMap::with_capacity(old_entries.len());
        for (index, entry) in old_entries.iter().enumerate() {
            if let Some(entry) = entry {
                index_by_key.insert(entry.key.clone(), index);
            }
        }

        let mut removed = Vec::new();
        for entry in &mut old_entries {
            let should_remove = entry
                .as_ref()
                .is_some_and(|entry| !desired_keys.contains(&entry.key));
            if should_remove {
                let entry = entry.take().expect("entry disappeared");
                removed.push(entry.instance.owner());
            }
        }
        if !removed.is_empty() {
            for root in removed {
                world.entity_mut(root).despawn();
            }
            world.flush();
        }

        let mut new_entries = Vec::with_capacity(desired.len());
        for (key, item) in desired {
            if let Some(index) = index_by_key.remove(&key) {
                let entry = old_entries[index].take().expect("entry disappeared");
                let root = entry.instance.owner();
                let needs_update = match world
                    .get::<Signal>(root)
                    .and_then(|signal| signal.try_get::<C::Item>())
                {
                    Some(current) => current != &item,
                    None => true,
                };
                if needs_update {
                    if let Some(mut signal) = world.get_mut::<Signal>(root) {
                        *signal.get_mut::<C::Item>() = item;
                    } else {
                        world.entity_mut(root).insert(item.into_signal());
                    }
                }
                new_entries.push(entry);
            } else {
                let root = if let Some(entity) = initial.take() {
                    entity
                } else {
                    let entity = world.spawn_empty().id();
                    if parent.is_none() {
                        link_root_to_owner(world, owner, entity);
                    }
                    entity
                };
                world.entity_mut(root).insert(item.into_signal());
                let handle = ReadSignalHandle::from_entity(root);
                let view = (self.item_view)(handle);
                let instance = match view.spawn_into(world, root) {
                    Ok(instance) => instance,
                    Err(error) => {
                        if world.get_entity(root).is_ok() {
                            world.entity_mut(root).despawn();
                        }
                        for entry in new_entries.drain(..) {
                            world.entity_mut(entry.instance.owner()).despawn();
                        }
                        for entry in std::mem::take(&mut old_entries).into_iter().flatten() {
                            world.entity_mut(entry.instance.owner()).despawn();
                        }
                        world.flush();
                        self.entries = Vec::new();
                        return Err(error);
                    }
                };
                new_entries.push(Entry { key, instance });
            }
        }

        if let Some(entity) = initial.take() {
            world.entity_mut(entity).despawn();
            world.flush();
        }
        for entry in old_entries.into_iter().flatten() {
            world.entity_mut(entry.instance.owner()).despawn();
        }

        if let Some(parent) = parent {
            if world.get_entity(parent).is_err() {
                for entry in new_entries.drain(..) {
                    world.entity_mut(entry.instance.owner()).despawn();
                }
                world.flush();
                self.entries = Vec::new();
                return Err("list parent was despawned".into());
            }
            for (index, entry) in new_entries.iter().enumerate() {
                let root = entry.instance.owner();
                let target = start_index + index;
                let length = world
                    .get::<Children>(parent)
                    .map(|children| children.len())
                    .unwrap_or(0);
                world
                    .entity_mut(parent)
                    .insert_children(target.min(length), &[root]);
            }
        }

        self.entries = new_entries;
        self.last_changed = Some(changed_tick);
        Ok(())
    }
}

use std::{
    collections::{HashMap, HashSet},
    hash::Hash,
    sync::Arc,
};

use bevy_ecs::{
    change_detection::Tick, entity::Entity, error::BevyError, hierarchy::Children, world::World,
};
use leimi_reactivity::{IntoSignal, ReadSignalHandle, Signal, SignalHandle, WorldReactivityExt};

use crate::view::{View, ViewDef, ViewInstance, link_root_to_owner};

/// A collection that can be iterated by shared reference.
///
/// Reactive keyed and position-indexed lists need to re-read their source on
/// every change, so one-shot iterators are not supported here. Materialize such
/// iterators into a `Vec` (or another collection in this trait) inside a memo
/// first. A plain `IntoIterator` can be used as a static list instead.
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

/// A reactive collection whose rows are identified by their current position.
pub struct IndexedList<C: ListCollection> {
    source: ReadSignalHandle<C>,
}

impl<C: ListCollection, K> Clone for KeyedList<C, K> {
    fn clone(&self) -> Self {
        Self {
            source: self.source.clone(),
            key: self.key.clone(),
        }
    }
}

impl<C: ListCollection> Clone for IndexedList<C> {
    fn clone(&self) -> Self {
        Self {
            source: self.source.clone(),
        }
    }
}

/// Adds list constructors to reactive collection handles.
pub trait ListExt {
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

    /// Builds a position-indexed list source.
    ///
    /// Rows are identified by their position instead of by key. When the
    /// collection changes, the item at each position updates its signal while
    /// the mounted row and its local state stay in place.
    fn indexed(&self) -> IndexedList<Self::Collection>
    where
        <Self::Collection as ListCollection>::Item: Clone + PartialEq + Send + Sync + 'static;
}

impl<C> ListExt for ReadSignalHandle<C>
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

    fn indexed(&self) -> IndexedList<C>
    where
        C::Item: Clone + PartialEq + Send + Sync + 'static,
    {
        IndexedList {
            source: self.clone(),
        }
    }
}

impl<C> ListExt for SignalHandle<C>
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

    fn indexed(&self) -> IndexedList<C>
    where
        C::Item: Clone + PartialEq + Send + Sync + 'static,
    {
        IndexedList {
            source: self.read(),
        }
    }
}

/// Kept as an alias for code that imported the keyed-only extension trait.
pub use ListExt as KeyedListExt;

#[doc(hidden)]
pub trait ListSlotRuntime: Send + Sync {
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
    index_signal: Option<Entity>,
}

pub(crate) struct KeyedListDriver<C: ListCollection, K, F> {
    source: ReadSignalHandle<C>,
    key: KeyFn<C::Item, K>,
    item_view: F,
    use_index: bool,
    entries: Vec<Entry<K>>,
    last_changed: Option<Tick>,
}

impl<C: ListCollection, K, F> KeyedListDriver<C, K, F> {
    pub(crate) fn new(list: KeyedList<C, K>, item_view: F, use_index: bool) -> Self {
        Self {
            source: list.source,
            key: list.key,
            item_view,
            use_index,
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
    F: Fn(ReadSignalHandle<C::Item>, ReadSignalHandle<usize>) -> ViewDef + Send + Sync + 'static,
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
        for (position, (key, item)) in desired.into_iter().enumerate() {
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
                let index_signal = if self.use_index {
                    Some(world.spawn_signal(position, root).id())
                } else {
                    None
                };
                let item_handle = ReadSignalHandle::from_entity(root);
                let index_handle = match index_signal {
                    Some(entity) => ReadSignalHandle::<usize>::from_entity(entity),
                    None => ReadSignalHandle::<usize>::default(),
                };
                let view = (self.item_view)(item_handle, index_handle);
                let instance = view.spawn_into(world, root)?;
                new_entries.push(Entry {
                    key,
                    instance,
                    index_signal,
                });
            }
        }

        if let Some(entity) = initial.take() {
            world.entity_mut(entity).despawn();
            world.flush();
        }
        for entry in old_entries.into_iter().flatten() {
            world.entity_mut(entry.instance.owner()).despawn();
        }

        for (position, entry) in new_entries.iter().enumerate() {
            let Some(index_signal) = entry.index_signal else {
                continue;
            };
            let needs_update = world
                .get::<Signal>(index_signal)
                .and_then(|signal| signal.try_get::<usize>())
                .is_none_or(|current| *current != position);
            if needs_update
                && let Some(mut signal) = world.get_mut::<Signal>(index_signal)
                && let Some(value) = signal.try_get_mut::<usize>()
            {
                *value = position;
            }
        }

        if let Some(parent) = parent {
            if world.get_entity(parent).is_err() {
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

pub(crate) struct IndexedListDriver<C: ListCollection, F> {
    source: ReadSignalHandle<C>,
    item_view: F,
    entries: Vec<ViewInstance>,
    last_changed: Option<Tick>,
}

impl<C: ListCollection, F> IndexedListDriver<C, F> {
    pub(crate) fn new(list: IndexedList<C>, item_view: F) -> Self {
        Self {
            source: list.source,
            item_view,
            entries: Vec::new(),
            last_changed: None,
        }
    }
}

impl<C, F> ListSlotRuntime for IndexedListDriver<C, F>
where
    C: ListCollection + Send + Sync + 'static,
    C::Item: Clone + PartialEq + Send + Sync + 'static,
    F: Fn(ReadSignalHandle<C::Item>, usize) -> ViewDef + Send + Sync + 'static,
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
            (
                collection.items().cloned().collect::<Vec<_>>(),
                ticks.changed,
            )
        };

        let mut old_entries = std::mem::take(&mut self.entries)
            .into_iter()
            .map(Some)
            .collect::<Vec<_>>();

        if old_entries.len() > desired.len() {
            for entry in old_entries.drain(desired.len()..).flatten() {
                world.entity_mut(entry.owner()).despawn();
            }
            world.flush();
        }

        let mut new_entries = Vec::with_capacity(desired.len());
        for (position, item) in desired.into_iter().enumerate() {
            if let Some(entry) = old_entries.get_mut(position).and_then(Option::take) {
                let root = entry.owner();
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
                let view = (self.item_view)(handle, position);
                let instance = view.spawn_into(world, root)?;
                new_entries.push(instance);
            }
        }

        if let Some(entity) = initial.take() {
            world.entity_mut(entity).despawn();
            world.flush();
        }
        for entry in old_entries.into_iter().flatten() {
            world.entity_mut(entry.owner()).despawn();
        }

        if let Some(parent) = parent {
            if world.get_entity(parent).is_err() {
                return Err("list parent was despawned".into());
            }
            for (position, entry) in new_entries.iter().enumerate() {
                let root = entry.owner();
                let target = start_index + position;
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

pub(crate) struct StaticListDriver<T, F> {
    items: Option<Vec<T>>,
    item_view: F,
    entries: Vec<ViewInstance>,
}

impl<T, F> StaticListDriver<T, F> {
    pub(crate) fn new(items: Vec<T>, item_view: F) -> Self {
        Self {
            items: Some(items),
            item_view,
            entries: Vec::new(),
        }
    }
}

impl<T, F> ListSlotRuntime for StaticListDriver<T, F>
where
    T: Send + Sync + 'static,
    F: Fn(T, usize) -> ViewDef + Send + Sync + 'static,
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
        let Some(items) = self.items.take() else {
            return Ok(());
        };

        let mut new_entries = Vec::with_capacity(items.len());
        for (position, item) in items.into_iter().enumerate() {
            let root = if let Some(entity) = initial.take() {
                entity
            } else {
                let entity = world.spawn_empty().id();
                if parent.is_none() {
                    link_root_to_owner(world, owner, entity);
                }
                entity
            };
            let view = (self.item_view)(item, position);
            let instance = view.spawn_into(world, root)?;
            new_entries.push(instance);
        }

        if let Some(entity) = initial.take() {
            world.entity_mut(entity).despawn();
            world.flush();
        }

        if let Some(parent) = parent {
            if world.get_entity(parent).is_err() {
                return Err("list parent was despawned".into());
            }
            for (position, entry) in new_entries.iter().enumerate() {
                let root = entry.owner();
                let target = start_index + position;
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
        Ok(())
    }
}

/// Converts a `for` source into the runtime list slot driver it represents.
#[doc(hidden)]
pub trait ForSource {
    type ItemArg;
    type IndexArg;

    #[doc(hidden)]
    fn into_driver<F>(self, item_view: F, use_index: bool) -> Box<dyn ListSlotRuntime>
    where
        F: Fn(Self::ItemArg, Self::IndexArg) -> ViewDef + Send + Sync + 'static;
}

impl<C, K> ForSource for KeyedList<C, K>
where
    C: ListCollection + Send + Sync + 'static,
    C::Item: Clone + PartialEq + Send + Sync + 'static,
    K: Eq + Hash + Clone + Send + Sync + 'static,
{
    type ItemArg = ReadSignalHandle<C::Item>;
    type IndexArg = ReadSignalHandle<usize>;

    fn into_driver<F>(self, item_view: F, use_index: bool) -> Box<dyn ListSlotRuntime>
    where
        F: Fn(ReadSignalHandle<C::Item>, ReadSignalHandle<usize>) -> ViewDef
            + Send
            + Sync
            + 'static,
    {
        Box::new(KeyedListDriver::new(self, item_view, use_index))
    }
}

impl<C> ForSource for IndexedList<C>
where
    C: ListCollection + Send + Sync + 'static,
    C::Item: Clone + PartialEq + Send + Sync + 'static,
{
    type ItemArg = ReadSignalHandle<C::Item>;
    type IndexArg = usize;

    fn into_driver<F>(self, item_view: F, _use_index: bool) -> Box<dyn ListSlotRuntime>
    where
        F: Fn(ReadSignalHandle<C::Item>, usize) -> ViewDef + Send + Sync + 'static,
    {
        Box::new(IndexedListDriver::new(self, item_view))
    }
}

impl<I> ForSource for I
where
    I: IntoIterator,
    I::Item: Send + Sync + 'static,
{
    type ItemArg = I::Item;
    type IndexArg = usize;

    fn into_driver<F>(self, item_view: F, _use_index: bool) -> Box<dyn ListSlotRuntime>
    where
        F: Fn(I::Item, usize) -> ViewDef + Send + Sync + 'static,
    {
        let items: Vec<I::Item> = self.into_iter().collect();
        Box::new(StaticListDriver::new(items, item_view))
    }
}

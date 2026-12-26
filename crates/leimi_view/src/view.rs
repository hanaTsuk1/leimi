use std::{cell::RefCell, sync::Arc};

use bevy_app::{App, Plugin};
use bevy_ecs::{
    component::Component,
    entity::Entity,
    error::BevyError,
    hierarchy::{ChildOf, Children},
    query::With,
    schedule::IntoScheduleConfigs,
    world::World,
};
use bevy_scene::{EntityWorldMutSceneExt, Scene, SceneList, WorldSceneExt};
use leimi_compose::ComposeBuilder;
use leimi_reactivity::{ApplyEffectSet, ReactivitySchedule, ReadSignalHandle};

use crate::{
    component::{PendingComponentRemovals, retry_pending_component_removals},
    context::{self, ContextFrame, ContextHandle, ContextScope, ViewContextScope},
    list::{ForSource, ListSlotRuntime},
};

type ChildSpawn =
    Box<dyn FnOnce(&mut World, Entity) -> Result<ViewInstance, BevyError> + Send + 'static>;
type ViewRecipe = dyn Fn() -> ViewTarget + Send + Sync;

enum ViewTarget {
    Scene(Box<dyn Scene>),
    SceneList(Box<dyn SceneList>),
}

#[derive(Component)]
#[relationship(relationship_target = ViewRoots)]
struct ViewRootOf(Entity);

#[derive(Component, Default)]
#[relationship_target(relationship = ViewRootOf, linked_spawn)]
struct ViewRoots(Vec<Entity>);

/// Marks an entity that mounts a child view collected by `view!`.
#[derive(Component, Default, Clone)]
pub struct SubViewIndex(pub usize);

/// Collects view declarations while a [`ViewDef`] recipe runs.
///
/// Reactive declarations live in [`ComposeBuilder`]; view structure
/// declarations (children and slots) are recorded here as well. Nothing is
/// spawned until the view is actually spawned, so every spawn gets its own
/// independent state.
#[derive(Default)]
pub struct ViewBuilder {
    compose: ComposeBuilder,
    context: ContextFrame,
    children: Vec<Option<ChildSpawn>>,
    slots: Vec<SlotDef>,
}

impl ViewBuilder {
    pub(crate) fn provide_context<T: Clone + Send + Sync + 'static>(
        &mut self,
        handle: &ContextHandle<T>,
        value: T,
    ) {
        self.context.provide(handle, value);
    }

    pub(crate) fn lookup_context<T: Clone + 'static>(
        &self,
        handle: &ContextHandle<T>,
    ) -> Option<T> {
        self.context.lookup(handle)
    }

    fn take_context_scope(&mut self) -> Option<Arc<ContextScope>> {
        std::mem::take(&mut self.context).into_scope()
    }

    fn add_conditional(
        &mut self,
        condition: ReadSignalHandle<usize>,
        branches: Vec<ViewDef>,
    ) -> usize {
        let index = self.slots.len();
        self.slots.push(SlotDef::Conditional(ConditionalDef {
            condition,
            branches,
        }));
        index
    }

    fn add_list(&mut self, driver: Box<dyn ListSlotRuntime>) -> usize {
        let index = self.slots.len();
        self.slots.push(SlotDef::List(driver));
        index
    }

    fn add_child<V: View>(&mut self, view: V) -> usize {
        let index = self.children.len();
        self.children.push(Some(Box::new(move |world, entity| {
            view.spawn_into(world, entity)
        })));
        index
    }
}

thread_local! {
    static CURRENT_VIEW_BUILDER: RefCell<Option<ViewBuilder>> =
        const { RefCell::new(None) };
}

struct ViewBuilderGuard;

impl Drop for ViewBuilderGuard {
    fn drop(&mut self) {
        CURRENT_VIEW_BUILDER.with(|slot| {
            *slot.borrow_mut() = None;
        });
    }
}

fn enter_view_builder(builder: ViewBuilder) -> ViewBuilderGuard {
    CURRENT_VIEW_BUILDER.with(|slot| {
        let mut slot = slot.borrow_mut();
        assert!(
            slot.is_none(),
            "nested view recipes are not supported; child views should be spawned after the parent recipe"
        );
        *slot = Some(builder);
    });
    ViewBuilderGuard
}

pub(crate) fn with_current_builder<R>(function: impl FnOnce(&mut ViewBuilder) -> R) -> R {
    CURRENT_VIEW_BUILDER.with(|slot| {
        let mut slot = slot.borrow_mut();
        let builder = slot
            .as_mut()
            .expect("view builder is not active; call this inside a view recipe");
        function(builder)
    })
}

/// Collects a child view for the currently running parent recipe and returns
/// the index stored in [`SubViewIndex`].
pub fn subview<V: View>(view: V) -> usize {
    with_current_builder(|builder| builder.add_child(view))
}

/// Registers a conditional child slot for the currently running view recipe.
///
/// `condition` must produce a branch index, where an index outside of
/// `branches` means that no branch is mounted.
#[doc(hidden)]
pub fn conditional(condition: ReadSignalHandle<usize>, branches: Vec<ViewDef>) -> usize {
    with_current_builder(|builder| builder.add_conditional(condition, branches))
}

/// Registers a list slot for the currently running view recipe.
#[doc(hidden)]
pub fn list_slot<S, F>(source: S, use_index: bool, item_view: F) -> usize
where
    S: ForSource,
    F: Fn(S::ItemArg, S::IndexArg) -> ViewDef + Send + Sync + 'static,
{
    with_current_builder(|builder| builder.add_list(source.into_driver(item_view, use_index)))
}

/// A view that can be spawned into a [`World`].
///
/// Implement this trait when you want a function signature such as
/// `fn counter() -> impl View`. The `view!` macro produces a [`ViewDef`],
/// which implements this trait.
///
/// `spawn` returns a system taking `&mut World`. This lets the view be added
/// to a schedule or queued as a Bevy command:
///
/// ```ignore
/// app.add_systems(Startup, counter_view.spawn());
/// commands.queue(counter_view().spawn());
/// world.run_system_once(counter_view.spawn());
/// ```
pub trait View: Send + Sync + 'static {
    fn spawn(
        &self,
    ) -> impl FnMut(&mut World) -> Result<ViewInstance, BevyError> + Send + Sync + 'static;

    /// Spawns this view into an existing entity.
    ///
    /// For a single-scene view, that entity becomes the root. For a scene
    /// list, it becomes the owner and the display roots are placed beside it.
    fn spawn_into(&self, world: &mut World, entity: Entity) -> Result<ViewInstance, BevyError>;
}

/// A recipe that produces a BSN scene and its reactive state.
///
/// The recipe is run on every [`ViewDef::spawn`], which is what makes state
/// independent per view instance.
#[derive(Clone)]
pub struct ViewDef {
    build: Arc<ViewRecipe>,
}

impl ViewDef {
    pub fn new<F, S>(build: F) -> Self
    where
        F: Fn() -> S + Send + Sync + 'static,
        S: Scene + 'static,
    {
        Self {
            build: Arc::new(move || ViewTarget::Scene(Box::new(build()) as Box<dyn Scene>)),
        }
    }

    pub fn new_scene_list<F, L>(build: F) -> Self
    where
        F: Fn() -> L + Send + Sync + 'static,
        L: SceneList + 'static,
    {
        Self {
            build: Arc::new(move || ViewTarget::SceneList(Box::new(build()) as Box<dyn SceneList>)),
        }
    }

    fn build_recipe(&self) -> (ViewTarget, ViewBuilder) {
        let _compose_guard = leimi_compose::enter();
        let _guard = enter_view_builder(ViewBuilder {
            context: ContextFrame::new(context::current_context_parent()),
            ..Default::default()
        });
        let target = (self.build)();
        let mut builder = CURRENT_VIEW_BUILDER
            .with(|slot| slot.borrow_mut().take())
            .expect("view builder disappeared during recipe");
        builder.compose = leimi_compose::take();
        (target, builder)
    }

    fn spawn_root(&self, world: &mut World) -> Result<ViewInstance, BevyError> {
        let (target, mut builder) = context::with_context_parent(None, || self.build_recipe());
        let context_scope = builder.take_context_scope();

        match target {
            ViewTarget::Scene(scene) => {
                let root = world.spawn_empty().id();

                // The root exists first so signals/memos can be owned by it.
                builder.compose.materialize_state(world, root);
                install_scope(world, root, &mut builder);
                world.entity_mut(root).apply_scene(scene)?;
                if let Some(scope) = context_scope {
                    world.entity_mut(root).insert(ViewContextScope(scope));
                }
                builder.compose.materialize_effects(world, root);
                setup_slots(world, root, &[root])?;
                spawn_subviews(world, &[root], &mut builder.children, root)?;
                builder.compose.materialize_behaviors(world, root);

                Ok(ViewInstance {
                    owner: root,
                    roots: vec![root],
                })
            }
            ViewTarget::SceneList(scene_list) => {
                // A scene list has no single root, so use a hidden owner.
                let owner = world.spawn_empty().id();
                builder.compose.materialize_state(world, owner);
                install_scope(world, owner, &mut builder);

                let roots = world.spawn_scene_list(scene_list)?;
                link_roots_to_owner(world, owner, &roots);
                if let Some(scope) = context_scope {
                    world.entity_mut(owner).insert(ViewContextScope(scope));
                }
                builder.compose.materialize_effects(world, owner);
                setup_slots(world, owner, &roots)?;
                spawn_subviews(world, &roots, &mut builder.children, owner)?;
                builder.compose.materialize_behaviors(world, owner);

                Ok(ViewInstance { owner, roots })
            }
        }
    }

    fn spawn_into(&self, world: &mut World, owner: Entity) -> Result<ViewInstance, BevyError> {
        let (target, mut builder) = self.build_recipe();
        let context_scope = builder.take_context_scope();

        match target {
            ViewTarget::Scene(scene) => {
                builder.compose.materialize_state(world, owner);
                install_scope(world, owner, &mut builder);
                world.entity_mut(owner).apply_scene(scene)?;
                if let Some(scope) = context_scope {
                    world.entity_mut(owner).insert(ViewContextScope(scope));
                }
                builder.compose.materialize_effects(world, owner);
                setup_slots(world, owner, &[owner])?;
                spawn_subviews(world, &[owner], &mut builder.children, owner)?;
                builder.compose.materialize_behaviors(world, owner);
                Ok(ViewInstance {
                    owner,
                    roots: vec![owner],
                })
            }
            ViewTarget::SceneList(scene_list) => {
                builder.compose.materialize_state(world, owner);
                install_scope(world, owner, &mut builder);
                let roots = world.spawn_scene_list(scene_list)?;
                link_roots_to_owner(world, owner, &roots);

                // A scene list has no single root. Keep `owner` as the
                // lifecycle entity and place the display roots next to it
                // in its parent's UI hierarchy.
                let parent = world.get::<ChildOf>(owner).map(ChildOf::parent);
                if let Some(parent) = parent {
                    let insert_index = world
                        .get::<Children>(parent)
                        .map(|children| {
                            children
                                .iter()
                                .position(|&child| child == owner)
                                .map_or(children.len(), |index| index + 1)
                        })
                        .unwrap_or(0);
                    world
                        .entity_mut(parent)
                        .insert_children(insert_index, &roots);
                }

                if let Some(scope) = context_scope {
                    world.entity_mut(owner).insert(ViewContextScope(scope));
                }
                builder.compose.materialize_effects(world, owner);
                setup_slots(world, owner, &roots)?;
                spawn_subviews(world, &roots, &mut builder.children, owner)?;
                builder.compose.materialize_behaviors(world, owner);
                Ok(ViewInstance { owner, roots })
            }
        }
    }
}

fn link_roots_to_owner(world: &mut World, owner: Entity, roots: &[Entity]) {
    for &root in roots {
        world.entity_mut(root).insert(ViewRootOf(owner));
    }
}

fn spawn_subviews(
    world: &mut World,
    roots: &[Entity],
    children: &mut [Option<ChildSpawn>],
    owner: Entity,
) -> Result<(), BevyError> {
    let mut markers = Vec::new();
    for &root in roots {
        collect_subview_markers(world, root, &mut markers);
    }
    let context_scope = world
        .get::<ViewContextScope>(owner)
        .map(|scope| scope.0.clone());
    for (entity, index) in markers {
        let child = children
            .get_mut(index)
            .and_then(Option::take)
            .unwrap_or_else(|| panic!("subview index {index} has no matching child view"));
        context::with_context_parent(context_scope.clone(), || child(world, entity))?;
    }
    Ok(())
}

fn collect_subview_markers(world: &mut World, entity: Entity, markers: &mut Vec<(Entity, usize)>) {
    if let Some(marker) = world.entity_mut(entity).take::<SubViewIndex>() {
        markers.push((entity, marker.0));
    }
    let children = world
        .entity(entity)
        .get::<Children>()
        .map(|children| children.to_vec())
        .unwrap_or_default();
    for child in children {
        collect_subview_markers(world, child, markers);
    }
}

impl View for ViewDef {
    fn spawn(
        &self,
    ) -> impl FnMut(&mut World) -> Result<ViewInstance, BevyError> + Send + Sync + 'static {
        let view = self.clone();
        move |world| view.spawn_root(world)
    }

    fn spawn_into(&self, world: &mut World, owner: Entity) -> Result<ViewInstance, BevyError> {
        ViewDef::spawn_into(self, world, owner)
    }
}

/// Allows a view factory function to be used directly as a system.
///
/// ```ignore
/// fn counter() -> impl View { view! { ... } }
/// app.add_systems(Startup, counter.spawn());
/// ```
pub trait SpawnViewSystem {
    fn spawn(self) -> impl FnMut(&mut World) -> Result<(), BevyError> + Send + Sync + 'static;
}

impl<F, V> SpawnViewSystem for F
where
    F: FnMut() -> V + Send + Sync + 'static,
    V: View,
{
    fn spawn(mut self) -> impl FnMut(&mut World) -> Result<(), BevyError> + Send + Sync + 'static {
        move |world| {
            let view = self();
            let mut spawn = view.spawn();
            spawn(world)?;
            Ok(())
        }
    }
}

/// The spawned result of a [`View`].
///
/// `owner` is the lifecycle entity: despawning it despawns the reactive state
/// and, for a [`SceneList`](bevy_scene::SceneList), every root too. For a
/// single-scene view, `owner` is the scene root itself.
pub struct ViewInstance {
    owner: Entity,
    roots: Vec<Entity>,
}

impl ViewInstance {
    pub fn owner(&self) -> Entity {
        self.owner
    }

    pub fn roots(&self) -> &[Entity] {
        &self.roots
    }

    pub fn root(&self) -> Option<Entity> {
        self.roots.first().copied()
    }

    pub fn into_roots(self) -> Vec<Entity> {
        self.roots
    }
}

struct ConditionalDef {
    condition: ReadSignalHandle<usize>,
    branches: Vec<ViewDef>,
}

enum SlotDef {
    Conditional(ConditionalDef),
    List(Box<dyn ListSlotRuntime>),
}

/// Marks a scene entity that hosts a conditional child slot.
///
/// Inserted by `view!` and consumed during view spawning.
#[derive(Component, Default, Clone)]
#[doc(hidden)]
pub struct SubViewCondition(pub usize);

/// Marks a scene entity that hosts a keyed list slot.
///
/// Inserted by `view!` and consumed during view spawning.
#[derive(Component, Default, Clone)]
#[doc(hidden)]
pub struct SubViewList(pub usize);

/// Runtime state for dynamically mounted children of a view.
///
/// The component lives on the view's owner entity. Slot state lives here
/// rather than on a child instance so that the slot can outlive any particular
/// instance it mounts.
#[derive(Component)]
pub struct ViewScope {
    slots: Vec<Option<ViewSlot>>,
}

impl ViewScope {
    fn new(definitions: Vec<SlotDef>) -> Self {
        let slots = definitions
            .into_iter()
            .map(|definition| {
                let kind = match definition {
                    SlotDef::Conditional(definition) => SlotKind::Conditional(ConditionalState {
                        condition: definition.condition,
                        branches: definition.branches,
                        current: None,
                        current_branch: None,
                    }),
                    SlotDef::List(driver) => SlotKind::List(driver),
                };
                Some(ViewSlot {
                    placement: SlotPlacement::default(),
                    initial: None,
                    kind,
                })
            })
            .collect();
        Self { slots }
    }
}

struct ViewSlot {
    placement: SlotPlacement,
    initial: Option<Entity>,
    kind: SlotKind,
}

impl ViewSlot {
    fn root_count(&self) -> usize {
        let mounted = match &self.kind {
            SlotKind::Conditional(state) => usize::from(state.current.is_some()),
            SlotKind::List(driver) => driver.root_count(),
        };
        mounted + usize::from(self.initial.is_some())
    }
}

enum SlotKind {
    Conditional(ConditionalState),
    List(Box<dyn ListSlotRuntime>),
}

struct ConditionalState {
    condition: ReadSignalHandle<usize>,
    branches: Vec<ViewDef>,
    current: Option<ViewInstance>,
    current_branch: Option<usize>,
}

#[derive(Default, Clone)]
struct SlotPlacement {
    parent: Option<Entity>,
    static_before: usize,
    order: usize,
}

fn install_scope(world: &mut World, owner: Entity, builder: &mut ViewBuilder) {
    if builder.slots.is_empty() {
        return;
    }
    let definitions = std::mem::take(&mut builder.slots);
    world.entity_mut(owner).insert(ViewScope::new(definitions));
}

fn setup_slots(world: &mut World, owner: Entity, roots: &[Entity]) -> Result<(), BevyError> {
    let Some(scope) = world.get::<ViewScope>(owner) else {
        return Ok(());
    };
    let slot_count = scope.slots.len();
    if slot_count == 0 {
        return Ok(());
    }

    let mut markers = Vec::new();
    for &root in roots {
        collect_slot_markers(world, root, &mut markers);
    }

    let mut infos = Vec::with_capacity(markers.len());
    for (entity, slot) in markers {
        let parent = world.get::<ChildOf>(entity).map(ChildOf::parent);
        let index = parent
            .and_then(|parent| {
                world
                    .get::<Children>(parent)
                    .and_then(|children| children.iter().position(|&child| child == entity))
            })
            .unwrap_or(0);
        infos.push(MarkerInfo {
            entity,
            slot,
            parent,
            index,
        });
    }

    let mut groups: Vec<(Option<Entity>, Vec<usize>)> = Vec::new();
    for (info_index, info) in infos.iter().enumerate() {
        if let Some((_, group)) = groups.iter_mut().find(|(parent, _)| *parent == info.parent) {
            group.push(info_index);
        } else {
            groups.push((info.parent, vec![info_index]));
        }
    }

    let mut seen = vec![false; slot_count];
    for (_, mut group) in groups {
        group.sort_by_key(|&info_index| infos[info_index].index);
        for (order, info_index) in group.into_iter().enumerate() {
            let info = &infos[info_index];
            if info.slot >= slot_count {
                return Err(format!("view slot {} is out of range", info.slot).into());
            }
            if seen[info.slot] {
                return Err("view slot has multiple markers".into());
            }
            seen[info.slot] = true;

            let mut scope = world
                .get_mut::<ViewScope>(owner)
                .expect("view scope disappeared");
            let slot = scope.slots[info.slot]
                .as_mut()
                .expect("view slot disappeared");
            slot.placement = SlotPlacement {
                parent: info.parent,
                static_before: info.index.saturating_sub(order),
                order,
            };
            slot.initial = Some(info.entity);
        }
    }

    if let Some(missing) = seen.iter().position(|seen| !seen) {
        return Err(format!("view slot {missing} has no marker").into());
    }

    for info in &infos {
        let _ = world.entity_mut(info.entity).take::<SubViewCondition>();
        let _ = world.entity_mut(info.entity).take::<SubViewList>();
    }

    Ok(())
}

struct MarkerInfo {
    entity: Entity,
    slot: usize,
    parent: Option<Entity>,
    index: usize,
}

fn collect_slot_markers(world: &mut World, entity: Entity, markers: &mut Vec<(Entity, usize)>) {
    if let Some(marker) = world.entity(entity).get::<SubViewCondition>() {
        markers.push((entity, marker.0));
    } else if let Some(marker) = world.entity(entity).get::<SubViewList>() {
        markers.push((entity, marker.0));
    }
    let children = world
        .entity(entity)
        .get::<Children>()
        .map(|children| children.to_vec())
        .unwrap_or_default();
    for child in children {
        collect_slot_markers(world, child, markers);
    }
}

fn apply_view_slots(world: &mut World) -> Result<(), BevyError> {
    let owners = world
        .query_filtered::<Entity, With<ViewScope>>()
        .iter(world)
        .collect::<Vec<_>>();

    for owner in owners {
        let Some(slot_count) = world.get::<ViewScope>(owner).map(|scope| scope.slots.len()) else {
            continue;
        };
        for slot_index in 0..slot_count {
            if world.get_entity(owner).is_err() {
                break;
            }
            reconcile_slot(world, owner, slot_index)?;
        }
    }

    Ok(())
}

fn reconcile_slot(world: &mut World, owner: Entity, slot_index: usize) -> Result<(), BevyError> {
    let (parent, start_index) = {
        let Some(scope) = world.get::<ViewScope>(owner) else {
            return Ok(());
        };
        let Some(slot) = scope.slots.get(slot_index).and_then(Option::as_ref) else {
            return Ok(());
        };
        let placement = &slot.placement;
        if let Some(parent) = placement.parent {
            let mut start_index = placement.static_before;
            for (other_index, other) in scope.slots.iter().enumerate() {
                if other_index == slot_index {
                    continue;
                }
                let Some(other) = other else {
                    continue;
                };
                if other.placement.parent == Some(parent) && other.placement.order < placement.order
                {
                    start_index += other.root_count();
                }
            }
            (Some(parent), start_index)
        } else {
            (None, 0)
        }
    };

    let mut slot = world
        .get_mut::<ViewScope>(owner)
        .expect("view scope disappeared")
        .slots[slot_index]
        .take()
        .expect("view slot disappeared");
    let context_scope = world
        .get::<ViewContextScope>(owner)
        .map(|scope| scope.0.clone());
    let result = context::with_context_parent(context_scope, || {
        let ViewSlot { initial, kind, .. } = &mut slot;
        match kind {
            SlotKind::Conditional(state) => {
                reconcile_conditional_slot(world, owner, state, initial, parent, start_index)
            }
            SlotKind::List(driver) => driver.reconcile(world, owner, parent, start_index, initial),
        }
    });
    world
        .get_mut::<ViewScope>(owner)
        .expect("view scope disappeared")
        .slots[slot_index] = Some(slot);
    result
}

fn desired_branch(world: &World, state: &ConditionalState) -> Option<Option<usize>> {
    let index = *state.condition.peek(world)?;
    Some((index < state.branches.len()).then_some(index))
}

fn reconcile_conditional_slot(
    world: &mut World,
    owner: Entity,
    state: &mut ConditionalState,
    initial: &mut Option<Entity>,
    parent: Option<Entity>,
    start_index: usize,
) -> Result<(), BevyError> {
    let Some(desired) = desired_branch(world, state) else {
        return Ok(());
    };

    if state.current_branch == desired && initial.is_none() {
        return Ok(());
    }

    if state.current_branch != desired {
        if let Some(previous) = state.current.take() {
            world.entity_mut(previous.owner).despawn();
            // Despawn hooks and linked relationships queue their cleanup as commands.
            // Apply them before mounting a replacement so old reactive state and children
            // are gone and MemoOrder no longer contains the old memos.
            world.flush();
        }
        state.current = None;
        state.current_branch = None;
    }

    let Some(branch_index) = desired else {
        if let Some(entity) = initial.take() {
            world.entity_mut(entity).despawn();
            world.flush();
        }
        return Ok(());
    };

    if state.current_branch == Some(branch_index) {
        return Ok(());
    }

    let root = if let Some(entity) = initial.take() {
        entity
    } else {
        let entity = world.spawn_empty().id();
        let parent_cleans_root = if let Some(parent) = parent {
            if world.get_entity(parent).is_err() {
                return Err("conditional parent was despawned".into());
            }
            let index = world
                .get::<Children>(parent)
                .map(|children| start_index.min(children.len()))
                .unwrap_or(0);
            world.entity_mut(parent).insert_children(index, &[entity]);
            is_within_owner(world, parent, owner)
        } else {
            false
        };
        // A parent inside the owner's subtree will be removed with the owner.
        // For a conditional slot in a child scene-list view the parent is
        // outside that subtree, so the new root needs an explicit ownership
        // link to die with the slot owner when an outer boundary unmounts it.
        if !parent_cleans_root {
            link_root_to_owner(world, owner, entity);
        }
        entity
    };

    let branch = state.branches[branch_index].clone();
    let instance = branch.spawn_into(world, root)?;
    state.current = Some(instance);
    state.current_branch = Some(branch_index);

    Ok(())
}

pub(crate) fn link_root_to_owner(world: &mut World, owner: Entity, root: Entity) {
    world.entity_mut(root).insert(ViewRootOf(owner));
}

fn is_within_owner(world: &World, mut entity: Entity, owner: Entity) -> bool {
    loop {
        if entity == owner {
            return true;
        }
        let Some(parent) = world.get::<ChildOf>(entity).map(ChildOf::parent) else {
            return false;
        };
        entity = parent;
    }
}

/// Runs runtime view lifecycle reconciliation.
pub struct ViewPlugin;

impl Plugin for ViewPlugin {
    fn build(&self, app: &mut App) {
        app.init_resource::<PendingComponentRemovals>();
        app.add_systems(ReactivitySchedule, apply_view_slots.after(ApplyEffectSet));
        app.add_systems(
            ReactivitySchedule,
            retry_pending_component_removals.after(ApplyEffectSet),
        );
    }
}

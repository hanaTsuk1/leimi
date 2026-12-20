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
use leimi_reactivity::{
    ApplyEffectSet, EffectContext, IntoSignal, ReactivitySchedule, Signal, SignalHandle,
    SignalValue, WorldReactivityExt,
};

type ReactiveSpawn = Box<dyn FnOnce(&mut World, Entity) + Send + 'static>;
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

/// Collects reactive declarations while a [`ViewDef`] recipe runs.
///
/// Signals and memos are materialized before the scene is applied, while
/// effects are materialized after it. Nothing is spawned until the view is
/// actually spawned, so every spawn gets its own independent state.
#[derive(Default)]
pub struct ViewBuilder {
    state: Vec<ReactiveSpawn>,
    effects: Vec<ReactiveSpawn>,
    children: Vec<Option<ChildSpawn>>,
    conditionals: Vec<ConditionalDef>,
}

impl ViewBuilder {
    pub fn signal<T: SignalValue>(&mut self, value: T) -> SignalHandle<T> {
        let handle = SignalHandle::new();
        let bound = handle.clone();
        self.state.push(Box::new(move |world, owner| {
            let entity = world.spawn_signal(value, owner).id();
            bound.bind(entity);
        }));
        handle
    }

    pub fn memo<T: SignalValue, F>(&mut self, mut function: F) -> SignalHandle<T>
    where
        F: FnMut(EffectContext) -> T + Send + Sync + 'static,
    {
        let handle = SignalHandle::new();
        let bound = handle.clone();
        self.state.push(Box::new(move |world, owner| {
            let entity = world
                .spawn_memo(move |ctx| function(ctx).into_signal(), owner)
                .id();
            bound.bind(entity);
        }));
        handle
    }

    pub fn effect<F>(&mut self, function: F)
    where
        F: FnMut(EffectContext) + Send + Sync + 'static,
    {
        self.effects.push(Box::new(move |world, owner| {
            world.spawn_effect(function, owner);
        }));
    }

    fn add_conditional(&mut self, condition: SignalHandle<usize>, branches: Vec<ViewDef>) -> usize {
        let index = self.conditionals.len();
        self.conditionals.push(ConditionalDef {
            condition,
            branches,
        });
        index
    }

    fn add_child<V: View>(&mut self, view: V) -> usize {
        let index = self.children.len();
        self.children.push(Some(Box::new(move |world, entity| {
            view.spawn_into(world, entity)
        })));
        index
    }

    fn materialize_state(&mut self, world: &mut World, owner: Entity) {
        for declaration in self.state.drain(..) {
            declaration(world, owner);
        }
    }

    fn materialize_effects(&mut self, world: &mut World, owner: Entity) {
        for declaration in self.effects.drain(..) {
            declaration(world, owner);
        }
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

fn with_current_builder<R>(function: impl FnOnce(&mut ViewBuilder) -> R) -> R {
    CURRENT_VIEW_BUILDER.with(|slot| {
        let mut slot = slot.borrow_mut();
        let builder = slot
            .as_mut()
            .expect("view builder is not active; call this inside a view recipe");
        function(builder)
    })
}

/// Declares a signal and returns its handle.
///
/// Must be called while a [`ViewDef`] recipe is running.
pub fn signal<T: SignalValue>(value: T) -> SignalHandle<T> {
    with_current_builder(|builder| builder.signal(value))
}

/// Declares a memo and returns its handle.
///
/// Must be called while a [`ViewDef`] recipe is running.
pub fn memo<T: SignalValue, F>(function: F) -> SignalHandle<T>
where
    F: FnMut(EffectContext) -> T + Send + Sync + 'static,
{
    with_current_builder(|builder| builder.memo(function))
}

/// Declares an effect.
///
/// Must be called while a [`ViewDef`] recipe is running.
pub fn effect<F>(function: F)
where
    F: FnMut(EffectContext) + Send + Sync + 'static,
{
    with_current_builder(|builder| builder.effect(function));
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
pub fn conditional(condition: SignalHandle<usize>, branches: Vec<ViewDef>) -> usize {
    with_current_builder(|builder| builder.add_conditional(condition, branches))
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
        let _guard = enter_view_builder(ViewBuilder::default());
        let target = (self.build)();
        let builder = CURRENT_VIEW_BUILDER
            .with(|slot| slot.borrow_mut().take())
            .expect("view builder disappeared during recipe");
        (target, builder)
    }

    fn spawn_root(&self, world: &mut World) -> Result<ViewInstance, BevyError> {
        let (target, mut builder) = self.build_recipe();

        match target {
            ViewTarget::Scene(scene) => {
                let root = world.spawn_empty().id();

                // The root exists first so signals/memos can be owned by it.
                builder.materialize_state(world, root);
                install_scope(world, root, &mut builder);

                if let Err(error) = world.entity_mut(root).apply_scene(scene) {
                    world.entity_mut(root).despawn();
                    return Err(error.into());
                }

                builder.materialize_effects(world, root);
                if let Err(error) = setup_conditionals(world, root, &[root]) {
                    world.entity_mut(root).despawn();
                    return Err(error);
                }
                if let Err(error) = spawn_subviews(world, &[root], &mut builder.children) {
                    world.entity_mut(root).despawn();
                    return Err(error);
                }
                Ok(ViewInstance {
                    owner: root,
                    roots: vec![root],
                })
            }
            ViewTarget::SceneList(scene_list) => {
                // A scene list has no single root, so use a hidden owner.
                let owner = world.spawn_empty().id();
                builder.materialize_state(world, owner);
                install_scope(world, owner, &mut builder);

                let roots = match world.spawn_scene_list(scene_list) {
                    Ok(roots) => roots,
                    Err(error) => {
                        world.entity_mut(owner).despawn();
                        return Err(error.into());
                    }
                };

                link_roots_to_owner(world, owner, &roots);
                builder.materialize_effects(world, owner);
                if let Err(error) = setup_conditionals(world, owner, &roots) {
                    world.entity_mut(owner).despawn();
                    return Err(error);
                }
                if let Err(error) = spawn_subviews(world, &roots, &mut builder.children) {
                    world.entity_mut(owner).despawn();
                    return Err(error);
                }
                Ok(ViewInstance { owner, roots })
            }
        }
    }

    fn spawn_into(&self, world: &mut World, owner: Entity) -> Result<ViewInstance, BevyError> {
        let (target, mut builder) = self.build_recipe();

        match target {
            ViewTarget::Scene(scene) => {
                builder.materialize_state(world, owner);
                install_scope(world, owner, &mut builder);
                world.entity_mut(owner).apply_scene(scene)?;
                builder.materialize_effects(world, owner);
                setup_conditionals(world, owner, &[owner])?;
                spawn_subviews(world, &[owner], &mut builder.children)?;
                Ok(ViewInstance {
                    owner,
                    roots: vec![owner],
                })
            }
            ViewTarget::SceneList(scene_list) => {
                builder.materialize_state(world, owner);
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

                builder.materialize_effects(world, owner);
                setup_conditionals(world, owner, &roots)?;
                spawn_subviews(world, &roots, &mut builder.children)?;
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
) -> Result<(), BevyError> {
    let mut markers = Vec::new();
    for &root in roots {
        collect_subview_markers(world, root, &mut markers);
    }
    for (entity, index) in markers {
        let child = children
            .get_mut(index)
            .and_then(Option::take)
            .unwrap_or_else(|| panic!("subview index {index} has no matching child view"));
        child(world, entity)?;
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
    condition: SignalHandle<usize>,
    branches: Vec<ViewDef>,
}

/// Marks a scene entity that hosts a conditional child slot.
///
/// Inserted by `view!` and consumed during view spawning.
#[derive(Component, Default, Clone)]
#[doc(hidden)]
pub struct SubViewCondition(pub usize);

/// Runtime state for conditionally mounted children of a view.
///
/// The component lives on the view's owner entity. Conditional child state
/// lives here rather than on the child instance itself so that the slot can
/// outlive any particular instance of the branch.
#[derive(Component)]
pub struct ViewScope {
    slots: Vec<ConditionalSlot>,
}

impl ViewScope {
    fn new(definitions: Vec<ConditionalDef>) -> Self {
        Self {
            slots: definitions
                .into_iter()
                .map(|definition| ConditionalSlot {
                    condition: definition.condition,
                    branches: definition.branches,
                    placement: SlotPlacement::default(),
                    initial: None,
                    current: None,
                    current_branch: None,
                })
                .collect(),
        }
    }
}

struct ConditionalSlot {
    condition: SignalHandle<usize>,
    branches: Vec<ViewDef>,
    placement: SlotPlacement,
    initial: Option<Entity>,
    current: Option<ViewInstance>,
    current_branch: Option<usize>,
}

#[derive(Default)]
struct SlotPlacement {
    parent: Option<Entity>,
    static_before: usize,
    order: usize,
}

fn install_scope(world: &mut World, owner: Entity, builder: &mut ViewBuilder) {
    if builder.conditionals.is_empty() {
        return;
    }
    let definitions = std::mem::take(&mut builder.conditionals);
    world.entity_mut(owner).insert(ViewScope::new(definitions));
}

fn setup_conditionals(world: &mut World, owner: Entity, roots: &[Entity]) -> Result<(), BevyError> {
    let Some(scope) = world.get::<ViewScope>(owner) else {
        return Ok(());
    };
    let slot_count = scope.slots.len();
    if slot_count == 0 {
        return Ok(());
    }

    let mut markers = Vec::new();
    for &root in roots {
        collect_condition_markers(world, root, &mut markers);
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
                return Err(format!("conditional slot {} is out of range", info.slot).into());
            }
            if seen[info.slot] {
                return Err("conditional slot has multiple markers".into());
            }
            seen[info.slot] = true;

            let slot = &mut world
                .get_mut::<ViewScope>(owner)
                .expect("view scope disappeared")
                .slots[info.slot];
            slot.placement = SlotPlacement {
                parent: info.parent,
                static_before: info.index.saturating_sub(order),
                order,
            };
            slot.initial = Some(info.entity);
        }
    }

    if let Some(missing) = seen.iter().position(|seen| !seen) {
        return Err(format!("conditional slot {missing} has no marker").into());
    }

    for info in &infos {
        let _ = world.entity_mut(info.entity).take::<SubViewCondition>();
    }

    Ok(())
}

struct MarkerInfo {
    entity: Entity,
    slot: usize,
    parent: Option<Entity>,
    index: usize,
}

fn collect_condition_markers(
    world: &mut World,
    entity: Entity,
    markers: &mut Vec<(Entity, usize)>,
) {
    if let Some(marker) = world.entity(entity).get::<SubViewCondition>() {
        markers.push((entity, marker.0));
    }
    let children = world
        .entity(entity)
        .get::<Children>()
        .map(|children| children.to_vec())
        .unwrap_or_default();
    for child in children {
        collect_condition_markers(world, child, markers);
    }
}

fn apply_view_conditionals(world: &mut World) -> Result<(), BevyError> {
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
            reconcile_conditional_slot(world, owner, slot_index)?;
        }
    }

    Ok(())
}

fn desired_branch(world: &World, owner: Entity, slot_index: usize) -> Option<Option<usize>> {
    let scope = world.get::<ViewScope>(owner)?;
    let slot = scope.slots.get(slot_index)?;
    let condition_entity = slot.condition.try_get_entity()?;
    let signal = world.get::<Signal>(condition_entity)?;
    let index = signal.try_get::<usize>().copied()?;
    Some((index < slot.branches.len()).then_some(index))
}

fn insertion_index(world: &World, owner: Entity, slot_index: usize) -> usize {
    let Some(scope) = world.get::<ViewScope>(owner) else {
        return 0;
    };
    let Some(slot) = scope.slots.get(slot_index) else {
        return 0;
    };
    let Some(parent) = slot.placement.parent else {
        return 0;
    };

    let mut index = slot.placement.static_before;
    for (other_index, other) in scope.slots.iter().enumerate() {
        if other_index == slot_index {
            continue;
        }
        if other.placement.parent == Some(parent)
            && other.placement.order < slot.placement.order
            && other.current.is_some()
        {
            index += 1;
        }
    }
    index
}

fn reconcile_conditional_slot(
    world: &mut World,
    owner: Entity,
    slot_index: usize,
) -> Result<(), BevyError> {
    let Some(desired) = desired_branch(world, owner, slot_index) else {
        return Ok(());
    };

    let (current_branch, has_initial) = {
        let scope = world
            .get::<ViewScope>(owner)
            .expect("view scope disappeared");
        let slot = &scope.slots[slot_index];
        (slot.current_branch, slot.initial.is_some())
    };

    if current_branch == desired && !has_initial {
        return Ok(());
    }

    if current_branch != desired {
        let previous = {
            let mut scope = world
                .get_mut::<ViewScope>(owner)
                .expect("view scope disappeared");
            let slot = &mut scope.slots[slot_index];
            slot.current.take()
        };
        if let Some(instance) = previous {
            world.entity_mut(instance.owner).despawn();
            // Despawn hooks and linked relationships queue their cleanup as commands.
            // Apply them before mounting a replacement so old reactive state and children
            // are gone and MemoOrder no longer contains the old memos.
            world.flush();
        }
        let mut scope = world
            .get_mut::<ViewScope>(owner)
            .expect("view scope disappeared");
        let slot = &mut scope.slots[slot_index];
        slot.current = None;
        slot.current_branch = None;
    }

    let Some(branch_index) = desired else {
        let initial = {
            let mut scope = world
                .get_mut::<ViewScope>(owner)
                .expect("view scope disappeared");
            scope.slots[slot_index].initial.take()
        };
        if let Some(entity) = initial {
            world.entity_mut(entity).despawn();
            world.flush();
        }
        return Ok(());
    };

    let already_mounted = {
        let scope = world
            .get::<ViewScope>(owner)
            .expect("view scope disappeared");
        scope.slots[slot_index].current_branch == Some(branch_index)
    };
    if already_mounted {
        return Ok(());
    }

    let initial = {
        let mut scope = world
            .get_mut::<ViewScope>(owner)
            .expect("view scope disappeared");
        scope.slots[slot_index].initial.take()
    };

    let root = if let Some(entity) = initial {
        if world.get_entity(entity).is_err() {
            return Err("conditional mount entity was despawned".into());
        }
        entity
    } else {
        let entity = world.spawn_empty().id();
        let placement_parent = world
            .get::<ViewScope>(owner)
            .expect("view scope disappeared")
            .slots[slot_index]
            .placement
            .parent;
        if let Some(parent) = placement_parent {
            if world.get_entity(parent).is_err() {
                world.entity_mut(entity).despawn();
                return Err("conditional parent was despawned".into());
            }
            let index = insertion_index(world, owner, slot_index);
            let index = world
                .get::<Children>(parent)
                .map(|children| index.min(children.len()))
                .unwrap_or(0);
            world.entity_mut(parent).insert_children(index, &[entity]);
        } else {
            // A parentless conditional item is a top-level scene-list root. `owner`
            // is the hidden owner of the whole list, so it cannot be the branch root;
            // give the new root the same ownership relation as the original roots.
            world.entity_mut(entity).insert(ViewRootOf(owner));
        }
        entity
    };

    let branch = world
        .get::<ViewScope>(owner)
        .expect("view scope disappeared")
        .slots[slot_index]
        .branches[branch_index]
        .clone();

    match branch.spawn_into(world, root) {
        Ok(instance) => {
            let mut scope = world
                .get_mut::<ViewScope>(owner)
                .expect("view scope disappeared");
            let slot = &mut scope.slots[slot_index];
            slot.current = Some(instance);
            slot.current_branch = Some(branch_index);
        }
        Err(error) => {
            if world.get_entity(root).is_ok() {
                world.entity_mut(root).despawn();
                world.flush();
            }
            return Err(error);
        }
    }

    Ok(())
}

/// Runs runtime view lifecycle reconciliation.
pub struct ViewPlugin;

impl Plugin for ViewPlugin {
    fn build(&self, app: &mut App) {
        app.add_systems(
            ReactivitySchedule,
            apply_view_conditionals.after(ApplyEffectSet),
        );
    }
}

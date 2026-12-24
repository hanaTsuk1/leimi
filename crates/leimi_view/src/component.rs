use std::{
    any::{TypeId, type_name},
    collections::HashSet,
    marker::PhantomData,
    sync::Arc,
};

use bevy_ecs::{
    component::{Component, ComponentId, Mutable, StorageType},
    entity::Entity,
    resource::Resource,
    world::World,
};
use bevy_scene::{EntityWorldMutSceneExt, Scene};
use leimi_reactivity::EffectContext;

/// Identity token for one component binding.
///
/// Tokens are created by `view!` and stored both in the generated effect and
/// in a [`ComponentBindingMarker`] on the target entity. Comparing them lets
/// the effect detect two bindings that claim the same component type.
#[derive(Clone, Default)]
pub struct ComponentBindingToken(Arc<()>);

impl ComponentBindingToken {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn same(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
}

/// Marks one reactive binding for component type `C` on an entity.
///
/// The component is inserted by `view!`. At most one binding of a given
/// component type may exist on an entity.
#[doc(hidden)]
pub struct ComponentBindingMarker<C: Component> {
    token: ComponentBindingToken,
    owned_required: Vec<ComponentId>,
    marker: PhantomData<C>,
}

impl<C: Component> ComponentBindingMarker<C> {
    pub fn is_binding(&self, token: &ComponentBindingToken) -> bool {
        self.token.same(token)
    }
}

impl<C: Component> Clone for ComponentBindingMarker<C> {
    fn clone(&self) -> Self {
        Self {
            token: self.token.clone(),
            owned_required: self.owned_required.clone(),
            marker: PhantomData,
        }
    }
}

impl<C: Component> Component for ComponentBindingMarker<C> {
    const STORAGE_TYPE: StorageType = StorageType::Table;
    type Mutability = Mutable;
}

/// Builds the marker inserted for one component binding.
#[doc(hidden)]
pub fn component_binding_marker<C: Component>(
    token: ComponentBindingToken,
) -> ComponentBindingMarker<C> {
    ComponentBindingMarker {
        token,
        owned_required: Vec::new(),
        marker: PhantomData,
    }
}

/// Per-binding runtime state used by generated effects.
#[doc(hidden)]
#[derive(Default)]
pub struct ComponentBindingState {
    checked: bool,
    last_branch: Option<usize>,
}

impl ComponentBindingState {
    pub fn new() -> Self {
        Self::default()
    }

    /// Validates the binding marker and returns whether the target still exists.
    #[track_caller]
    pub fn prepare<C: Component>(
        &mut self,
        ctx: &EffectContext,
        target: Entity,
        token: &ComponentBindingToken,
    ) -> bool {
        if !ctx.entity_exists(target) {
            return false;
        }
        if !self.checked {
            let Some(marker) = ctx.try_get_component::<ComponentBindingMarker<C>>(target) else {
                panic!(
                    "component binding marker for `{}` is missing on entity {:?}",
                    std::any::type_name::<C>(),
                    target,
                );
            };
            if !marker.is_binding(token) {
                panic!(
                    "component `{}` is bound more than once on entity {:?}",
                    std::any::type_name::<C>(),
                    target,
                );
            }
            self.checked = true;
        }
        true
    }

    /// Whether the component is present and already matches `branch`.
    #[track_caller]
    pub fn needs_update<C: Component>(
        &self,
        ctx: &EffectContext,
        target: Entity,
        branch: usize,
    ) -> bool {
        self.last_branch == Some(branch) && ctx.has_component::<C>(target)
    }

    /// Inserts or replaces the component with a complete branch scene.
    #[track_caller]
    pub fn replace<C: Component, S: Scene>(
        &mut self,
        ctx: &mut EffectContext,
        target: Entity,
        branch: usize,
        scene: S,
    ) {
        let claim_required = !ctx.has_component::<C>(target);
        ctx.queue_command(move |world| {
            apply_component_scene::<C, S>(world, target, scene, claim_required);
        });
        self.last_branch = Some(branch);
    }

    /// Updates only the bound fields of an already present component.
    #[track_caller]
    pub fn update<C: Component<Mutability = Mutable>>(
        &mut self,
        ctx: &mut EffectContext,
        target: Entity,
        branch: usize,
        update: impl FnOnce(&mut C),
    ) {
        ctx.set_component::<C>(target, update);
        self.last_branch = Some(branch);
    }

    /// Removes the component and cleans up required components it introduced.
    #[track_caller]
    pub fn absent<C: Component>(&mut self, ctx: &mut EffectContext, target: Entity) {
        if ctx.has_component::<C>(target) {
            ctx.queue_command(move |world| remove_or_defer::<C>(world, target));
        }
        self.last_branch = None;
    }
}

#[derive(Resource, Default)]
pub(crate) struct PendingComponentRemovals {
    entries: Vec<PendingComponentRemoval>,
}

struct PendingComponentRemoval {
    entity: Entity,
    component: TypeId,
    retry: fn(&mut World, Entity) -> bool,
}

fn entity_component_ids(world: &World, entity: Entity) -> Option<Vec<ComponentId>> {
    world
        .get_entity(entity)
        .ok()
        .map(|entity| entity.archetype().iter_components().collect())
}

fn required_ids<C: Component>(world: &mut World) -> (ComponentId, Vec<ComponentId>) {
    let component_id = world.register_component::<C>();
    let required = world
        .components()
        .get_info(component_id)
        .map(|info| info.required_components().iter_ids().collect())
        .unwrap_or_default();
    (component_id, required)
}

fn apply_component_scene<C: Component, S: Scene>(
    world: &mut World,
    entity: Entity,
    scene: S,
    claim_required: bool,
) {
    if world.get_entity(entity).is_err() {
        return;
    }
    let (_, required_ids) = required_ids::<C>(world);
    let owned_required = if claim_required {
        let present = entity_component_ids(world, entity).unwrap_or_default();
        required_ids
            .into_iter()
            .filter(|required| !present.contains(required))
            .collect::<Vec<_>>()
    } else {
        Vec::new()
    };

    cancel_pending_removal::<C>(world, entity);
    if let Err(error) = world.entity_mut(entity).apply_scene(scene) {
        panic!(
            "failed to apply a conditional component scene for `{}`: {error:?}",
            type_name::<C>()
        );
    }

    if claim_required && let Some(mut marker) = world.get_mut::<ComponentBindingMarker<C>>(entity) {
        marker.owned_required = owned_required;
    }
}

fn remove_component_with_required<C: Component>(world: &mut World, entity: Entity) -> bool {
    let Some(component_id) = world.components().component_id::<C>() else {
        return true;
    };
    let Some(component_ids) = entity_component_ids(world, entity) else {
        return true;
    };
    if !component_ids.contains(&component_id) {
        return true;
    }

    let dependent = component_ids.iter().copied().find(|id| {
        if *id == component_id {
            return false;
        }
        world.components().get_info(*id).is_some_and(|info| {
            info.required_components()
                .iter_ids()
                .any(|required| required == component_id)
        })
    });
    if dependent.is_some() {
        return false;
    }

    let owned_required = world
        .get_mut::<ComponentBindingMarker<C>>(entity)
        .map(|mut marker| std::mem::take(&mut marker.owned_required))
        .unwrap_or_default();

    world.entity_mut(entity).remove::<C>();
    cancel_pending_removal::<C>(world, entity);
    if owned_required.is_empty() {
        return true;
    }

    let Some(remaining) = entity_component_ids(world, entity) else {
        return true;
    };
    let base = remaining
        .iter()
        .copied()
        .filter(|id| {
            if !owned_required.contains(id) {
                return true;
            }
            world
                .components()
                .get_info(*id)
                .is_some_and(|info| info.relationship_accessor().is_some())
        })
        .collect::<Vec<_>>();

    let mut still_needed = HashSet::new();
    for id in base {
        if let Some(info) = world.components().get_info(id) {
            still_needed.extend(info.required_components().iter_ids());
        }
    }

    let to_remove = owned_required
        .into_iter()
        .filter(|id| {
            remaining.contains(id)
                && !still_needed.contains(id)
                && world
                    .components()
                    .get_info(*id)
                    .is_some_and(|info| info.relationship_accessor().is_none())
        })
        .collect::<Vec<_>>();
    if !to_remove.is_empty() {
        world.entity_mut(entity).remove_by_ids(&to_remove);
    }
    true
}

fn remove_or_defer<C: Component>(world: &mut World, entity: Entity) {
    if remove_component_with_required::<C>(world, entity) {
        cancel_pending_removal::<C>(world, entity);
        return;
    }
    if world.get_resource::<PendingComponentRemovals>().is_none() {
        world.init_resource::<PendingComponentRemovals>();
    }
    let component = TypeId::of::<C>();
    let mut pending = world
        .get_resource_mut::<PendingComponentRemovals>()
        .expect("pending component removals were not initialized");
    if !pending
        .entries
        .iter()
        .any(|entry| entry.entity == entity && entry.component == component)
    {
        pending.entries.push(PendingComponentRemoval {
            entity,
            component,
            retry: retry_remove::<C>,
        });
    }
}

fn retry_remove<C: Component>(world: &mut World, entity: Entity) -> bool {
    remove_component_with_required::<C>(world, entity)
}

fn cancel_pending_removal<C: Component>(world: &mut World, entity: Entity) {
    let component = TypeId::of::<C>();
    if let Some(mut pending) = world.get_resource_mut::<PendingComponentRemovals>() {
        pending
            .entries
            .retain(|entry| !(entry.entity == entity && entry.component == component));
    }
}

pub(crate) fn retry_pending_component_removals(world: &mut World) {
    let entries = world
        .get_resource_mut::<PendingComponentRemovals>()
        .map(|mut pending| std::mem::take(&mut pending.entries))
        .unwrap_or_default();
    if entries.is_empty() {
        return;
    }
    let mut still_pending = Vec::new();
    for entry in entries {
        if !(entry.retry)(world, entry.entity) {
            still_pending.push(entry);
        }
    }
    if !still_pending.is_empty()
        && let Some(mut pending) = world.get_resource_mut::<PendingComponentRemovals>()
    {
        pending.entries.extend(still_pending);
    }
}

use std::collections::HashMap;

use bevy_app::{App, Plugin, Update};
use bevy_ecs::{
    entity::Entity,
    lifecycle::RemovedComponents,
    query::Changed,
    resource::Resource,
    schedule::IntoScheduleConfigs,
    system::{Query, Res},
};
use bevy_picking::hover::Hovered;
use leimi_compose::{on_cleanup, on_mount, signal};
use leimi_reactivity::{EntityHandle, ReadSignalHandle, SignalHandle, SignalQuery};

/// Holds the hover subscriptions registered by `use_hover` calls.
#[derive(Resource, Default)]
struct HoverRegistry {
    by_target: HashMap<Entity, Vec<SignalHandle<bool>>>,
}

impl HoverRegistry {
    fn subscribe(&mut self, target: Entity, handle: SignalHandle<bool>) {
        let Some(signal) = handle.try_get_entity() else {
            return;
        };
        let handles = self.by_target.entry(target).or_default();
        if handles
            .iter()
            .any(|existing| existing.try_get_entity() == Some(signal))
        {
            return;
        }
        handles.push(handle);
    }

    fn unsubscribe(&mut self, target: Entity, signal: Entity) {
        let Some(handles) = self.by_target.get_mut(&target) else {
            return;
        };
        handles.retain(|handle| handle.try_get_entity() != Some(signal));
        if handles.is_empty() {
            self.by_target.remove(&target);
        }
    }
}

/// Mounts the shared hover system.
pub struct UseHoverPlugin;

impl Plugin for UseHoverPlugin {
    fn build(&self, app: &mut App) {
        app.init_resource::<HoverRegistry>();
        app.add_systems(Update, sync_hover.run_if(has_hover_subscribers));
    }
}

/// Returns reactive hover state for `target`.
///
/// `Hovered(false)` is inserted when the target does not have it yet, because
/// Bevy picking only updates entities that carry `Hovered`.
///
/// Requires [`UseHoverPlugin`] to be mounted. Calling this hook registers its
/// signal with the plugin; the shared system only runs while at least one
/// signal is registered.
pub fn use_hover(target: EntityHandle) -> ReadSignalHandle<bool> {
    let hovered = signal(false);
    let registration = hovered.clone();
    let mount_target = target.clone();

    on_mount(move |world, _owner| {
        let target = mount_target.get_entity();
        let initial = if let Some(component) = world.get::<Hovered>(target) {
            component.get()
        } else {
            world.entity_mut(target).insert(Hovered(false));
            false
        };

        {
            let mut registry = world
                .get_resource_mut::<HoverRegistry>()
                .expect("use_hover requires UseHoverPlugin");
            registry.subscribe(target, registration.clone());
        }

        if initial {
            let _ = registration.try_set_world(world, |value| *value = true);
        }
    });

    let unregistration = hovered.clone();
    on_cleanup(move |world, _owner| {
        let Some(mut registry) = world.get_resource_mut::<HoverRegistry>() else {
            return;
        };
        let (Some(target), Some(signal)) =
            (target.try_get_entity(), unregistration.try_get_entity())
        else {
            return;
        };
        registry.unsubscribe(target, signal);
    });

    hovered.read()
}

fn has_hover_subscribers(registry: Res<HoverRegistry>) -> bool {
    !registry.by_target.is_empty()
}

fn sync_hover(
    changed: Query<(Entity, &Hovered), Changed<Hovered>>,
    mut removed: RemovedComponents<Hovered>,
    registry: Res<HoverRegistry>,
    mut signals: SignalQuery,
) {
    for (target, hovered) in &changed {
        if let Some(handles) = registry.by_target.get(&target) {
            for handle in handles {
                signals.set_if_neq(handle, |value| *value = hovered.get());
            }
        }
    }

    for target in removed.read() {
        if let Some(handles) = registry.by_target.get(&target) {
            for handle in handles {
                signals.set_if_neq(handle, |value| *value = false);
            }
        }
    }
}

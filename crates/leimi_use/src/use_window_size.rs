use bevy_app::{App, Plugin, Update};
use bevy_ecs::{
    entity::{Entities, Entity},
    query::With,
    resource::Resource,
    schedule::IntoScheduleConfigs,
    system::{In, Res, ResMut, Single},
};
use bevy_math::Vec2;
use bevy_window::{PrimaryWindow, Window};
use leimi_compose::{Operation, on_cleanup, on_mount, operation, signal};
use leimi_reactivity::{ReadSignalHandle, SignalHandle, SignalQuery};

/// Holds the signal handles registered by `use_window_size` calls.
#[derive(Resource, Default)]
struct WindowSizeRegistry {
    subscribers: Vec<SignalHandle<Vec2>>,
}

impl WindowSizeRegistry {
    fn subscribe(&mut self, handle: SignalHandle<Vec2>) {
        let Some(entity) = handle.try_get_entity() else {
            return;
        };
        if self
            .subscribers
            .iter()
            .any(|existing| existing.try_get_entity() == Some(entity))
        {
            return;
        }
        self.subscribers.push(handle);
    }

    fn unsubscribe(&mut self, entity: Entity) {
        self.subscribers
            .retain(|handle| handle.try_get_entity() != Some(entity));
    }

    fn has_subscribers(&self) -> bool {
        !self.subscribers.is_empty()
    }
}

/// Mounts the shared window-size system.
pub struct UseWindowSizePlugin;

impl Plugin for UseWindowSizePlugin {
    fn build(&self, app: &mut App) {
        app.init_resource::<WindowSizeRegistry>();
        app.add_systems(Update, sync_window_size.run_if(has_window_size_subscribers));
    }
}

/// A window-size source plus an operation for changing the window size.
pub struct UseWindowSize {
    /// The current logical window size.
    pub size: ReadSignalHandle<Vec2>,
    /// Resizes the primary window.
    pub set_size: Operation<Vec2>,
}

/// Returns reactive access to the primary window's size.
///
/// Requires [`UseWindowSizePlugin`] to be mounted. Calling this hook registers its
/// signal with the plugin; the shared system only runs while at least one
/// signal is registered.
pub fn use_window_size() -> UseWindowSize {
    let size = signal(Vec2::ZERO);

    let registration = size.clone();
    on_mount(move |world, _owner| {
        let mut registry = world
            .get_resource_mut::<WindowSizeRegistry>()
            .expect("use_window_size requires UseWindowSizePlugin");
        registry.subscribe(registration.clone());
    });

    let unregistration = size.clone();
    on_cleanup(move |world, _owner| {
        let Some(mut registry) = world.get_resource_mut::<WindowSizeRegistry>() else {
            return;
        };
        if let Some(entity) = unregistration.try_get_entity() {
            registry.unsubscribe(entity);
        }
    });

    let set_size = operation(
        |In(size): In<Vec2>, mut window: Single<&mut Window, With<PrimaryWindow>>| {
            window.resolution.set(size.x, size.y);
        },
    );

    UseWindowSize {
        size: size.read(),
        set_size,
    }
}

fn has_window_size_subscribers(registry: Res<WindowSizeRegistry>) -> bool {
    registry.has_subscribers()
}

fn sync_window_size(
    window: Single<&Window, With<PrimaryWindow>>,
    mut registry: ResMut<WindowSizeRegistry>,
    entities: &Entities,
    mut signals: SignalQuery,
) {
    let size = window.size();
    registry.subscribers.retain(|handle| {
        let Some(entity) = handle.try_get_entity() else {
            return false;
        };
        if !entities.contains(entity) {
            return false;
        }
        signals.set_if_neq(handle, |value| *value = size);
        true
    });
}

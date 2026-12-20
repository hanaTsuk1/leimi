use bevy_ecs::{component::Component, lifecycle::HookContext, world::DeferredWorld};
use leimi_reactivity::EntityHandle;

/// A forward reference to a node that will be spawned by a scene.
pub type NodeHandle = EntityHandle;

/// Binds the entity this component is inserted on to the wrapped handle.
#[derive(Component, Default, Clone)]
#[component(on_insert = on_insert_bind_node)]
pub struct BindNode(pub NodeHandle);

fn on_insert_bind_node(world: DeferredWorld, context: HookContext) {
    let handle = world
        .entity(context.entity)
        .get::<BindNode>()
        .expect("entity handle component was not inserted")
        .0
        .clone();
    handle.bind(context.entity);
}

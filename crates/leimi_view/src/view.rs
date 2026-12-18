use std::sync::Arc;

use bevy_ecs::{component::Component, entity::Entity, world::World};
use bevy_scene::{EntityWorldMutSceneExt, Scene, SceneList, SpawnSceneError, WorldSceneExt};
use leimi_reactivity::{EffectContext, IntoSignal, SignalHandle, SignalValue, WorldReactivityExt};

type ReactiveSpawn = Box<dyn FnOnce(&mut World, Entity) + Send + 'static>;
type ViewRecipe = dyn Fn(&mut ViewBuilder) -> ViewTarget + Send + Sync;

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

/// Collects reactive declarations while a [`View`] recipe runs.
///
/// Signals and memos are materialized before the scene is applied, while
/// effects are materialized after it. Nothing is spawned until the view is
/// actually spawned, so every spawn gets its own independent state.
#[derive(Default)]
pub struct ViewBuilder {
    state: Vec<ReactiveSpawn>,
    effects: Vec<ReactiveSpawn>,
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

/// A recipe that produces a BSN scene and its reactive state.
///
/// The recipe is run on every [`View::spawn`], which is what makes state
/// independent per view instance.
#[derive(Clone)]
pub struct View {
    build: Arc<ViewRecipe>,
}

impl View {
    pub fn new<F, S>(build: F) -> Self
    where
        F: Fn(&mut ViewBuilder) -> S + Send + Sync + 'static,
        S: Scene + 'static,
    {
        Self {
            build: Arc::new(move |builder| {
                ViewTarget::Scene(Box::new(build(builder)) as Box<dyn Scene>)
            }),
        }
    }

    pub fn new_scene_list<F, L>(build: F) -> Self
    where
        F: Fn(&mut ViewBuilder) -> L + Send + Sync + 'static,
        L: SceneList + 'static,
    {
        Self {
            build: Arc::new(move |builder| {
                ViewTarget::SceneList(Box::new(build(builder)) as Box<dyn SceneList>)
            }),
        }
    }

    /// Spawns this view, creating its reactive entities and scene now.
    pub fn spawn(&self, world: &mut World) -> Result<ViewInstance, SpawnSceneError> {
        let mut builder = ViewBuilder::default();
        match (self.build)(&mut builder) {
            ViewTarget::Scene(scene) => {
                let root = world.spawn_empty().id();

                // The root exists first so signals/memos can be owned by it.
                builder.materialize_state(world, root);

                if let Err(error) = world.entity_mut(root).apply_scene(scene) {
                    world.entity_mut(root).despawn();
                    return Err(error);
                }

                builder.materialize_effects(world, root);
                Ok(ViewInstance {
                    owner: root,
                    roots: vec![root],
                })
            }
            ViewTarget::SceneList(scene_list) => {
                // A scene list has no single root, so use a hidden owner.
                let owner = world.spawn_empty().id();
                builder.materialize_state(world, owner);

                let roots = match world.spawn_scene_list(scene_list) {
                    Ok(roots) => roots,
                    Err(error) => {
                        world.entity_mut(owner).despawn();
                        return Err(error);
                    }
                };

                for &root in &roots {
                    world.entity_mut(root).insert(ViewRootOf(owner));
                }

                builder.materialize_effects(world, owner);
                Ok(ViewInstance { owner, roots })
            }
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

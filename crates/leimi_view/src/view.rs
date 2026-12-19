use std::{cell::RefCell, rc::Rc, sync::Arc};

use bevy_ecs::{component::Component, entity::Entity, error::BevyError, world::World};
use bevy_scene::{EntityWorldMutSceneExt, Scene, SceneList, SpawnSceneError, WorldSceneExt};
use leimi_reactivity::{EffectContext, IntoSignal, SignalHandle, SignalValue, WorldReactivityExt};

type ReactiveSpawn = Box<dyn FnOnce(&mut World, Entity) + Send + 'static>;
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

/// Collects reactive declarations while a [`ViewDef`] recipe runs.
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

thread_local! {
    static CURRENT_VIEW_BUILDER: RefCell<Option<Rc<RefCell<ViewBuilder>>>> =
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

fn enter_view_builder(builder: Rc<RefCell<ViewBuilder>>) -> ViewBuilderGuard {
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
        let builder = slot
            .borrow()
            .clone()
            .expect("view builder is not active; call this inside a view recipe");
        let mut builder = builder.borrow_mut();
        function(&mut builder)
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

    fn spawn(&self, world: &mut World) -> Result<ViewInstance, SpawnSceneError> {
        let builder = Rc::new(RefCell::new(ViewBuilder::default()));
        let target = {
            let _guard = enter_view_builder(builder.clone());
            (self.build)()
        };
        let mut builder = match Rc::try_unwrap(builder) {
            Ok(builder) => builder.into_inner(),
            Err(_) => panic!("view builder is still referenced after the recipe returned"),
        };

        match target {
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

impl View for ViewDef {
    fn spawn(
        &self,
    ) -> impl FnMut(&mut World) -> Result<ViewInstance, BevyError> + Send + Sync + 'static {
        let view = self.clone();
        move |world| view.spawn(world).map_err(Into::into)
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

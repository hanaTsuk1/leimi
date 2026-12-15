use std::{
    any::{Any, type_name},
    cell::UnsafeCell,
    ops::{Deref, DerefMut},
};

use bevy_app::{App, Plugin, PostUpdate};
use bevy_ecs::{
    change_detection::DetectChanges,
    component::Component,
    entity::{Entity, EntityHashMap, EntityHashSet},
    relationship::RelationshipSourceCollection,
    resource::Resource,
    schedule::IntoScheduleConfigs,
    system::{Commands, Query, Res},
    world::{EntityWorldMut, Mut, World},
};

pub trait SignalValue: Any + Send + Sync {}

impl<T: Any + Send + Sync> SignalValue for T {}

#[derive(Component)]
pub struct Signal(Box<dyn SignalValue>);

impl Signal {
    #[track_caller]
    pub fn get<T: 'static>(&self) -> &T {
        if let Some(value) = self.try_get() {
            value
        } else {
            panic!("failed to find a signal of type `{}`", type_name::<T>());
        }
    }

    #[track_caller]
    pub fn get_mut<T: 'static>(&mut self) -> &mut T {
        if let Some(value) = self.try_get_mut() {
            value
        } else {
            panic!(
                "failed to find a mutable signal of type `{}`",
                type_name::<T>()
            );
        }
    }

    pub fn try_get<T: 'static>(&self) -> Option<&T> {
        let value = self.0.as_ref();
        (value as &dyn Any).downcast_ref::<T>()
    }

    pub fn try_get_mut<T: 'static>(&mut self) -> Option<&mut T> {
        let value = self.0.as_mut();
        (value as &mut dyn Any).downcast_mut::<T>()
    }
}

pub trait IntoSignal {
    fn into_signal(self) -> Signal;
}

impl<T: SignalValue> IntoSignal for T {
    fn into_signal(self) -> Signal {
        Signal(Box::new(self))
    }
}

#[derive(Component)]
pub struct Effect(FunctionEffect);

impl Deref for Effect {
    type Target = FunctionEffect;

    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

impl DerefMut for Effect {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.0
    }
}

type EffectFunction = dyn FnMut(EffectContext) + Send + Sync;

pub struct FunctionEffect {
    cb: Box<EffectFunction>,
}

impl FunctionEffect {
    fn new(cb: Box<EffectFunction>) -> Self {
        Self { cb }
    }

    fn run(&mut self, ctx: EffectContext) {
        (self.cb)(ctx)
    }
}

#[derive(Component)]
pub struct Memo(FunctionMemo);

impl Deref for Memo {
    type Target = FunctionMemo;

    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

impl DerefMut for Memo {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.0
    }
}

type MemoFunction = dyn (FnMut(EffectContext) -> Signal) + Send + Sync;

pub struct FunctionMemo {
    cb: Box<MemoFunction>,
}

impl FunctionMemo {
    fn new(cb: Box<MemoFunction>) -> Self {
        Self { cb }
    }

    fn run(&mut self, ctx: EffectContext) -> Signal {
        (self.cb)(ctx)
    }
}

#[derive(Resource, Default)]
struct MemoOrder(Vec<Entity>);

#[derive(Component)]
pub struct EffectDependency(EntityHashSet);

pub struct EffectContext<'w, 's, 'a> {
    value: EntityHashMap<Mut<'a, Signal>>,
    entity: Entity,
    commands: UnsafeCell<&'a mut Commands<'w, 's>>,
}

impl<'w, 's, 'a> EffectContext<'w, 's, 'a> {
    #[track_caller]
    pub fn get<T: 'static, R>(&self, entity: Entity, cb: impl Fn(&T) -> R) -> R {
        if let Some(signal) = self.value.get(&entity) {
            self.manage_relationship(entity);
            let value = signal.get::<T>();
            cb(value)
        } else {
            panic!("entity has no signal while calling `get`");
        }
    }

    #[track_caller]
    pub fn set<T: 'static>(&mut self, entity: Entity, cb: impl Fn(&mut T)) {
        if let Some(signal) = self.value.get_mut(&entity) {
            let value = signal.get_mut::<T>();
            cb(value);
        } else {
            panic!("entity has no signal while calling `set`");
        }
    }

    fn manage_relationship(&self, entity: Entity) {
        self.insert_effect_dependency(entity);
    }

    fn insert_effect_dependency(&self, entity: Entity) {
        unsafe {
            self.commands
                .as_mut_unchecked()
                .entity(self.entity)
                .entry::<EffectDependency>()
                .and_modify(move |mut set| {
                    set.0.add(entity);
                })
                .or_insert(EffectDependency(EntityHashSet::from_iter([entity])))
        };
    }
}

fn apply_memo(
    memo_order: Res<MemoOrder>,
    mut memos: Query<(Entity, &mut Memo, Option<&EffectDependency>)>,
    mut signals: Query<(Entity, Mut<Signal>)>,
    mut commands: Commands,
) {
    let mut order_memos = memos.iter_many_mut(&memo_order.0).matched();

    while let Some((entity, mut memo, effect_dependency)) = order_memos.fetch_next() {
        let changed = if let Some(effect_dependency) = effect_dependency {
            effect_dependency.0.iter().any(|&entity| {
                signals
                    .get(entity)
                    .expect("failed to find signal associated with memo")
                    .1
                    .is_changed()
            })
        } else {
            true
        };

        if changed {
            let value = signals.iter_mut().collect();
            commands.entity(entity).remove::<EffectDependency>();
            let ctx = EffectContext {
                value,
                entity,
                commands: UnsafeCell::new(&mut commands),
            };

            let value = memo.run(ctx);
            if let Ok((_, mut signal)) = signals.get_mut(entity) {
                *signal = value;
            }
        }
    }
}

fn apply_effect(
    effects: Query<(Entity, &mut Effect, Option<&EffectDependency>)>,
    mut signals: Query<(Entity, Mut<Signal>)>,
    mut commands: Commands,
) {
    for (entity, mut effect, effect_dependency) in effects {
        let changed = if let Some(effect_dependency) = effect_dependency {
            effect_dependency.0.iter().any(|&entity| {
                signals
                    .get(entity)
                    .expect("failed to find signal associated with effect")
                    .1
                    .is_changed()
            })
        } else {
            true
        };

        if changed {
            let value = signals.iter_mut().collect();
            commands.entity(entity).remove::<EffectDependency>();
            let ctx = EffectContext {
                value,
                entity,
                commands: UnsafeCell::new(&mut commands),
            };

            effect.run(ctx);
        }
    }
}

pub trait WorldExt {
    fn spawn_signal(&mut self, value: impl SignalValue) -> EntityWorldMut<'_>;

    fn spawn_effect(
        &mut self,
        cb: impl FnMut(EffectContext) + Send + Sync + 'static,
    ) -> EntityWorldMut<'_>;

    fn spawn_memo(
        &mut self,
        cb: impl (FnMut(EffectContext) -> Signal) + Send + Sync + 'static,
    ) -> EntityWorldMut<'_>;
}

impl WorldExt for World {
    fn spawn_signal(&mut self, value: impl SignalValue) -> EntityWorldMut<'_> {
        self.spawn(Signal(Box::new(value)))
    }

    fn spawn_effect(
        &mut self,
        cb: impl FnMut(EffectContext) + Send + Sync + 'static,
    ) -> EntityWorldMut<'_> {
        self.spawn(Effect(FunctionEffect::new(Box::new(cb))))
    }

    fn spawn_memo(
        &mut self,
        cb: impl (FnMut(EffectContext) -> Signal) + Send + Sync + 'static,
    ) -> EntityWorldMut<'_> {
        let entity = self.resource_scope(|world, mut memo_order: Mut<MemoOrder>| {
            let entity = world
                .spawn((Memo(FunctionMemo::new(Box::new(cb))), Signal(Box::new(()))))
                .id();
            memo_order.0.push(entity);
            entity
        });

        self.entity_mut(entity)
    }
}

pub struct ReactivityPlugin;

impl Plugin for ReactivityPlugin {
    fn build(&self, app: &mut App) {
        app.init_resource::<MemoOrder>()
            .add_systems(PostUpdate, (apply_memo, apply_effect).chain());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_conditional_memo() {
        let mut app = App::new();
        app.add_plugins(ReactivityPlugin);
        let world = app.world_mut();
        let flag = world.spawn_signal(true).id();
        let count = world.spawn_signal(0u32).id();
        let memo = world
            .spawn_memo(move |ctx| {
                let flag = ctx.get::<bool, _>(flag, |a| *a);
                if flag {
                    ctx.get::<u32, _>(count, |a| *a).into_signal()
                } else {
                    0.into_signal()
                }
            })
            .id();
        app.update();
        let world = app.world_mut();
        let effect_dependency = world.entity(memo).get::<EffectDependency>().unwrap();
        assert_eq!(effect_dependency.0.len(), 2);

        world
            .entity_mut(flag)
            .modify_component(|singal: &mut Signal| *singal.get_mut() = false);
        app.update();
        let world = app.world_mut();
        let effect_dependency = world.entity(memo).get::<EffectDependency>().unwrap();
        assert_eq!(effect_dependency.0.len(), 1);
    }
}

use std::{thread, time::Duration};

use bevy_app::{App, Startup, Update};
use bevy_ecs::{component::Component, query::With, system::Query, world::World};
use leimi::{IntoSignal, ReactivityPlugin, Signal, WorldExt};

fn main() {
    let mut app = App::new();
    app.add_plugins(ReactivityPlugin);
    app.add_systems(Startup, setup);
    app.add_systems(Update, update_count);
    app.set_runner(|mut app| {
        loop {
            app.update();
            thread::sleep(Duration::from_secs(1));
        }
    });
    app.run();
}

#[derive(Component)]
struct Count;

fn setup(world: &mut World) {
    let count = world.spawn_signal(0u32).insert(Count).id();
    let double_count = world
        .spawn_memo(move |ctx| (*ctx.get::<u32>(count) * 2).into_signal())
        .id();
    let double_count_plus_one = world
        .spawn_memo(move |ctx| (*ctx.get::<u32>(double_count) + 1).into_signal())
        .id();
    world.spawn_effect(move |ctx| {
        let value = ctx.get::<u32>(double_count_plus_one);
        println!("value: {}", value);
    });
}

fn update_count(counts: Query<&mut Signal, With<Count>>) {
    for mut count in counts {
        if let Some(value) = count.try_get_mut::<u32>() {
            *value += 1;
        }
    }
}

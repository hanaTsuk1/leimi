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
        .spawn_memo(move |ctx| ctx.get::<u32, _>(count, |v| v * 2).into_signal())
        .id();
    let double_count_plus_one = world
        .spawn_memo(move |ctx| ctx.get::<u32, _>(double_count, |v| v + 1).into_signal())
        .id();
    world.spawn_effect(move |ctx| {
        ctx.get::<u32, _>(double_count_plus_one, |v| {
            println!("value: {}", v);
        });
    });
}

fn update_count(counts: Query<&mut Signal, With<Count>>) {
    for mut count in counts {
        if let Some(value) = count.try_get_mut::<u32>() {
            *value += 1;
        }
    }
}

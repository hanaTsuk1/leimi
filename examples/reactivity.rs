use std::{thread, time::Duration};

use bevy::{
    app::{App, Startup, Update},
    ecs::{component::Component, query::With, system::Query, world::World},
};
use leimi::{IntoSignal, LeimiPlugin, Signal, WorldReactivityExt};

fn main() {
    App::new()
        .add_plugins(LeimiPlugin)
        .add_systems(Startup, setup)
        .add_systems(Update, update_count)
        .set_runner(|mut app| {
            loop {
                app.update();
                thread::sleep(Duration::from_secs(1));
            }
        })
        .run();
}

#[derive(Component)]
struct Count;

fn setup(world: &mut World) {
    let owner = world.spawn_owner().id();
    let count = world.spawn_signal(0u32, owner).insert(Count).id();
    let double_count = world
        .spawn_memo(move |ctx| (*ctx.get::<u32>(count) * 2).into_signal(), owner)
        .id();
    let double_count_plus_one = world
        .spawn_memo(
            move |ctx| (*ctx.get::<u32>(double_count) + 1).into_signal(),
            owner,
        )
        .id();
    world.spawn_effect(
        move |ctx| {
            let value = ctx.get::<u32>(double_count_plus_one);
            println!("value: {}", value);
        },
        owner,
    );
}

fn update_count(counts: Query<&mut Signal, With<Count>>) {
    for mut count in counts {
        if let Some(value) = count.try_get_mut::<u32>() {
            *value += 1;
        }
    }
}

# Leimi

基于 Bevy ECS 和 BSN 的响应式声明式视图

## 功能

- `signal` / `memo` / `effect` 声明响应式，`memo` 和 `effect` 在依赖的 `signal` 变化时重新执行
- 用 Bevy 自带的 `bsn!` / `bsn_list!` 描述场景
- `view!` 把响应式声明和 BSN 场景组合在一起

## 使用

```rust
fn app() -> impl View {
    view! {
        let count = signal(0u32);
        let doubled = memo(|ctx| *count.get(&ctx) * 2);

        effect(|mut ctx| {
            let value = *doubled.get(&ctx);
            ctx.set_component::<Text>(text.get_entity(), |text| {
                text.0 = value.to_string();
            });
        });

        bsn_list! {
            Camera2d
            --
            #container
            Node {
                flex_direction: FlexDirection::Column,
                padding: UiRect::axes(px(20.), px(20.)),
            }
            Children [
                #text
                Text("")
                --
                #button
                Button
                Node {
                    padding: UiRect::axes(px(20.), px(10.)),
                }
                Text("+1")
                on(|_: On<PointerClick>, mut signals: Query<&mut Signal>| {
                    let mut signal = signals.get_mut(count.get_entity()).unwrap();
                    *signal.get_mut::<u32>() += 1;
                })
            ]
        }
    }
}

fn main() {
    App::new()
        .add_plugins((DefaultPlugins, LeimiPlugin))
        .add_systems(Startup, app.spawn())
        .run();
}
```

## view! 和 bsn! 结合

- `#text` 会在 view 里生成同名 `text`，用于获取bsn entity
- `memo` / `effect` / `on` 的闭包会自动处理已知 handle 的 clone/move

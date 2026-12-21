# Leimi

基于 Bevy ECS 和 BSN 的声明式视图

## 功能

- `signal` / `memo` / `effect` 声明响应式，`memo` 和 `effect` 在依赖的 `signal` 变化时重新执行
- 用 Bevy 自带的 `bsn!` / `bsn_list!` 描述场景
- `view!` 把响应式声明和 BSN 场景组合在一起
- 用 `>child()` 在 view 中嵌套其他 view
- 用 `if` / `else if` / `else` 条件渲染子项
- 用 `for ... in ...keyed(...)` 渲染 keyed 列表
- 用 `bind(signal)` 直接绑定组件属性

## 使用

```rust
fn app() -> impl View {
    view! {
        bsn_list! {
            Camera2d
            --
            >counter()
        }
    }
}

fn counter() -> impl View {
    view! {
        let count = signal(0u32);

        bsn! {
            #container
            Node {
                flex_direction: FlexDirection::Column,
                padding: UiRect::axes(px(20.), px(20.)),
            }
            Children [
                #text
                Text(bind(count))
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


## 属性绑定

```rust
fn card() -> impl View {
    view! {
        let title = signal("Hello".to_string());
        let image_path = signal("ui/card.png".to_string());

        bsn! {
            #text
            Text(bind(title))

            #portrait
            ImageNode {
                image: bind(image_path),
            }
        }
    }
}
```

Bevy 内置组件（`Text`、`ImageNode`、`TextFont` 等）可直接使用；类型转换由 `BindValue` 处理，已内置常见 UI/文本类型。
具名字段和元组字段都支持；元组组件里 `bind` 参数后面不能再跟普通参数。

## 条件渲染

```rust
fn panel(show: SignalHandle<bool>) -> impl View {
    view! {
        bsn! {
            #root
            Children [
                #title
                Label("title")
                --
                if show {
                    >panel_content()
                } else {
                    >placeholder()
                }
                --
                #tail
                Label("tail")
            ]
        }
    }
}
```

条件可以是普通 `bool`、`SignalHandle<bool>`（包括 memo），或 `|ctx| -> bool` 闭包


## 列表渲染

```rust
fn list(items: SignalHandle<Vec<Item>>) -> impl View {
    view! {
        bsn! {
            #root
            Children [
                for item in items.keyed(|item| item.id) {
                    >item_row(item)
                }
            ]
        }
    }
}

fn item_row(item: ReadSignalHandle<Item>) -> impl View {
    view! {
        effect(|mut ctx| {
            let text = item.get(&ctx).text.clone();
            ctx.set_component::<Label>(root.get_entity(), |label| {
                label.0 = text;
            });
        });

        bsn! {
            #root
            Label("")
        }
    }
}
```

## view! 和 bsn! 结合

- `#text` 会在 view 里生成同名 `text`，用于获取 bsn entity
- `memo` / `effect` / `on` 的闭包以及 `>child(...)` 的参数会自动处理捕获值的 clone/move
- `>child()` 会在当前实体上挂载子 view
- 父 view 的 handle 可以直接作为子 view 函数的参数传入

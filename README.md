# Leimi

基于 Bevy ECS 和 BSN 的声明式视图

## 功能

- `signal` / `memo` / `effect` 声明响应式，`memo` 和 `effect` 在依赖的 `signal` 变化时重新执行；值要求 `PartialEq`，值不变不传播
- `selector` 按 key 订阅选中状态，选择变化时只唤醒旧、新 key
- `async_memo` 声明异步数据，`loading` / `errored` 负责加载和错误边界
- 用 Bevy 自带的 `bsn!` / `bsn_list!` 描述场景
- `view!` 把响应式声明和 BSN 场景组合在一起
- 用 `>child()` 在 view 中嵌套其他 view
- 用 `if` / `else if` / `else` 条件渲染子项
- 用 `for ... in ...` 渲染 keyed、index 和静态列表
- 用 `context` 沿 view 树提供和读取上下文
- 用 `bind(signal)` 直接绑定组件属性
- `leimi_use` 提供组合式工具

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
                on(|_: On<PointerClick>, mut signals: SignalQuery| {
                    signals.set(&count, |value| {
                        *value += 1;
                    });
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

`SignalQuery` 用于读写 signal，`ReadSignalQuery` 只读。Bevy 可以据此安排系统访问：只读系统不会声明 signal 的可写访问

## 属性绑定

```rust
fn card() -> impl View {
    view! {
        let title = signal("Hello");
        let image_path = signal("ui/card.png");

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

## 条件组件

`if` / `else` 可以直接包组件 patch，分支里也可以继续写 `bind`：

```rust
view! {
    let show = signal(true);
    let strength = signal(1.0f32);

    bsn! {
        #root
        Node
        if show {
            Highlight {
                strength: bind(strength),
            }
            Selected
        } else {
            Dimmed
        }
    }
}
```

同一个实体上同一种组件只能绑定一次，重复会在编译期报错；patch 中引用到的局部值需要 `Clone`。移除组件时，会清理已经不再被需要的 required components。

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

## 相等性与 selector

signal 和 memo 的值要求 `PartialEq`：`set` 只在值变化时标记 signal，`memo` 输出相等时也不通知下游。`set` 需要 `Clone`；新值已经拥有时用 `set_to`，强制通知用 `set_always` 或 `touch`。

`selector` 读取选择信号，为每个 key 建立独立的 bool 信号，切换选择时只更新旧、新 key。key 的类型与选择值相同；需要「未选中」时把选择值设为 `Option<K>`，key 也传 `Option<K>`。selector 和它的 key 都要在 view recipe 中声明：

```rust
let selected = signal(0u32);
let selector = selector(selected);
let is_selected = selector.selected(0u32);
```

`is_selected` 是 `ReadSignalHandle<bool>`，可直接用于条件、绑定或 memo。列表项用 `selected_for` 从 item 取 key：

```rust
let is_selected = selector.selected_for(&item, |item| item.id);
```


## 列表渲染

```rust
fn list(items: SignalHandle<Vec<Item>>) -> impl View {
    view! {
        bsn! {
            #root
            Children [
                for (item, index) in items.keyed(|item| item.id) {
                    >item_row(item, index)
                }
            ]
        }
    }
}

fn item_row(item: ReadSignalHandle<Item>, index: ReadSignalHandle<usize>) -> impl View {
    view! {
        let text = memo(|ctx| {
            let position = *index.get(&ctx);
            format!("{position}: {}", item.get(&ctx).text)
        });

        bsn! {
            #root
            Label(bind(text))
        }
    }
}
```

`for` 支持的三种来源：

| 写法 | item | index | 语义 |
| --- | --- | --- | --- |
| `items.keyed(|item| item.id)` | `ReadSignalHandle<Item>` | `ReadSignalHandle<usize>`（可选） | 按 key 复用行，重排不重建；index 随位置变化 |
| `items.indexed()` | `ReadSignalHandle<Item>` | `usize`（可选） | 按位置复用行；位置上的内容变化，index 不变 |
| 普通集合 `rows` | `Item` | `usize`（可选） | 静态挂载一次，不创建列表级 signal |

`.keyed()` / `.indexed()` 来自 `ListExt`。`index` 只有在写成 `for (item, index)` 时才会提供。

普通集合必须能产出 owned item（`Vec`、数组、迭代器等），列表本身不会创建 signal：

```rust
fn static_list(rows: Vec<Row>) -> impl View {
    view! {
        bsn! {
            #root
            Children [
                for (row, index) in rows {
                    >static_row(row, index)
                }
            ]
        }
    }
}
```

普通集合如果作为 view 参数从外部传入，recipe 每次执行会 clone 外层捕获，所以源集合还需要 `Clone`；也可以在 recipe 内直接构造。

`static_row` 直接接收 `Row` 和 `usize`；需要响应式更新时改用 signal + `.keyed()` 或 `.indexed()`。

## 上下文

`ContextHandle<T>` 是 key，上游用 `provide_context` 把值提供到当前 view 的整棵子树，下游在 recipe 里用 `use_context` 取最近的 provider。找不到会 panic，`try_use_context` 返回 `Option`。

```rust
context_key!(THEME, SignalHandle<Theme>);

fn app() -> impl View {
    view! {
        let theme = signal(Theme::Light);
        provide_context(&THEME, theme);

        bsn! {
            #root
            Children [ >panel() ]
        }
    }
}

fn panel() -> impl View {
    view! {
        let theme = use_context(&THEME);
        let label = memo(|ctx| match *theme.get(&ctx) {
            Theme::Light => "light",
            Theme::Dark => "dark",
        });

        bsn! {
            #root
            Text(bind(label))
        }
    }
}
```

- 条件分支、列表行和动态子 view 都会继承；内层提供覆盖外层，同一 view 重复提供 panic
- `use_context` 只能在 recipe 里调用，返回 clone；响应式值提供 signal handle
- key 用 `context_key!` 声明，也可以用 `context(value)` 在 recipe 里创建后向下传

完整示例见 `examples/context.rs`。

## 异步数据与边界

```rust
let user = async_memo(move |ctx| {
    let id = *user_id.get(&ctx);
    async move { api::load_user(id).await }
});

>errored(user, error_panel, |user| loading(user, loading_panel, profile_panel))
```

`loading` 在数据就绪前显示 fallback，之后保留 content；`errored` 在失败时显示错误 fallback，并提供 `reset` 重试。source 在 boundary 外层创建。完整示例见 `examples/async_boundary.rs`。

## 组合式工具

```rust
fn window_panel() -> impl View {
    view! {
        let window = use_window_size();

        bsn! {
            #root
            Text(bind(window.size))
        }
    }
}
```

完整示例见 `examples/use_window_size.rs`。

## ECS 状态响应式

组件和资源本身不是 signal。把 ECS 状态接入响应式系统有三种方式：

### 1. view 内声明内部 system

hook 自己声明一个 system，每帧读取组件或资源并写入 signal。实现简单，但每个 view 实例都会注册一个 system。

```rust
fn use_hovered(target: EntityHandle) -> ReadSignalHandle<bool> {
    let hovered = signal(false);
    let writer = hovered.clone();

    system(Update, move |components: Query<&Hovered>, mut signals: SignalQuery| {
        let value = target
            .try_get_entity()
            .and_then(|entity| components.get(entity).ok())
            .is_some_and(Hovered::get);
        signals.set(&writer, |slot| *slot = value);
    });

    hovered.read()
}
```

`Update` 这类标准 schedule 需要启用对应 feature，或用 `add_scoped_system_driver` 手动安装 driver。

### 2. use 层的共享类型化 system

由 use 插件注册一个静态 system，通过 registry 汇总所有 hook 实例，并使用 `Changed<Hovered>` 等 Query 过滤，只处理发生变化的实体。所有实例共用一个 system，效率更高，但需要为每种组件写专门的同步逻辑。

```rust
fn sync_hovered(
    changed: Query<(Entity, &Hovered), Changed<Hovered>>,
    subscriptions: Res<HoveredSubscriptions>,
    mut signals: SignalQuery,
) {
    for (entity, hovered) in &changed {
        if let Some(handles) = subscriptions.by_entity.get(&entity) {
            for handle in handles {
                signals.set(handle, |slot| *slot = hovered.get());
            }
        }
    }
}
```

### 3. 通用 ECS source

`component_signal` / `resource_signal` 通过共享 driver 检查 tick 和 presence，hook 只需要提供 selector。最通用，不需要为每个组件写 system；代价是 driver 会轮询所有注册的 source。

```rust
fn hover_button() -> impl View {
    view! {
        let hovered = component_signal(button, |value: Option<&Hovered>| {
            value.is_some_and(Hovered::get)
        });

        bsn! {
            #button
            Button
            Hovered(false)
            Text("Hover me")
            // 用 memo + bind 根据 hovered 更新样式
        }
    }
}
```

完整的 `component_signal` 示例见 `examples/hover.rs`。

## view! 和 bsn! 结合

- `#text` 会在 view 里生成同名 `text`，用于获取 bsn entity
- `memo` / `async_memo` / `effect` / `on` 的闭包会自动 move，并只 clone 实际用到的 handle
- `context` / `use_context` 的结果会被当作可自动 clone 的本地值处理
- 普通函数调用中直接作为参数传出的已知 handle 和外层捕获值会自动 clone
- `>child(...)` 的参数以及子 view 调用里的闭包会自动处理捕获值的 clone/move
- 由任意函数返回的本地 handle（例如 `operation`、`component_signal`）被多个闭包复用时仍需显式 clone；传给 `system` / `on_mount` 等普通回调的闭包也仍需自行处理捕获
- `>child()` 会在当前实体上挂载子 view
- 父 view 的 handle 可以直接作为子 view 函数的参数传入

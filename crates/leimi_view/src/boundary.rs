use std::sync::Arc;

use bevy_ecs::system::In;
use bevy_scene::{bsn, bsn_list};
use leimi_compose::{Operation, memo, operation};
use leimi_reactivity::{
    AsyncHandle, AsyncStatus, EffectContext, ReadSignalHandle, SignalQuery, refresh,
};
use variadics_please::all_tuples;

use crate::view::{SubViewCondition, SubViewIndex, View, ViewDef, conditional, subview};

/// A group of async sources that a boundary can wait on together.
///
/// Implemented for [`AsyncHandle`] and tuples of up to sixteen sources. The
/// [`Ready`](Self::Ready) type is the value handle, or a tuple of value handles,
/// that the boundary passes to its content. The [`Statuses`](Self::Statuses)
/// type is the status handle, or tuple of status handles, used by error
/// fallbacks.
pub trait AsyncSources: Clone + Send + Sync + 'static {
    /// The ready value handle or tuple of handles.
    type Ready: Clone + Send + Sync + 'static;

    /// The status handle or tuple of status handles.
    type Statuses: Clone + Send + Sync + 'static;

    /// Reads every source's status, which subscribes to all of them.
    fn all_have_value(&self, ctx: &EffectContext) -> bool;

    /// Reads every source's status and returns true when any of them failed.
    fn any_failed(&self, ctx: &EffectContext) -> bool;

    /// Returns the ready value handle or tuple of handles.
    fn ready(&self) -> Self::Ready;

    /// Returns the status handle or tuple of status handles.
    fn statuses(&self) -> Self::Statuses;

    /// Forces each failed source to run again.
    fn refresh_failed(&self, signals: &mut SignalQuery);
}

impl<T: 'static, E: 'static> AsyncSources for AsyncHandle<T, E> {
    type Ready = ReadSignalHandle<T>;
    type Statuses = ReadSignalHandle<AsyncStatus<E>>;

    fn all_have_value(&self, ctx: &EffectContext) -> bool {
        self.status().get(ctx).has_value()
    }

    fn any_failed(&self, ctx: &EffectContext) -> bool {
        self.status().get(ctx).is_failed()
    }

    fn ready(&self) -> Self::Ready {
        self.value()
    }

    fn statuses(&self) -> Self::Statuses {
        self.status()
    }

    fn refresh_failed(&self, signals: &mut SignalQuery) {
        if signals.get(&self.status()).is_failed() {
            refresh(self, signals);
        }
    }
}

macro_rules! impl_async_sources {
    ($(($S:ident, $s:ident)),*) => {
        impl<$($S),*> AsyncSources for ($($S,)*)
        where
            $($S: AsyncSources),*
        {
            type Ready = ($($S::Ready,)*);
            type Statuses = ($($S::Statuses,)*);

            fn all_have_value(&self, ctx: &EffectContext) -> bool {
                let ($($s,)*) = self;
                true $(&& $s.all_have_value(ctx))*
            }

            fn any_failed(&self, ctx: &EffectContext) -> bool {
                let ($($s,)*) = self;
                false $(|| $s.any_failed(ctx))*
            }

            fn ready(&self) -> Self::Ready {
                let ($($s,)*) = self;
                ($($s.ready(),)*)
            }

            fn statuses(&self) -> Self::Statuses {
                let ($($s,)*) = self;
                ($($s.statuses(),)*)
            }

            fn refresh_failed(&self, signals: &mut SignalQuery) {
                let ($($s,)*) = self;
                $($s.refresh_failed(signals);)*
            }
        }
    };
}

all_tuples!(impl_async_sources, 1, 16, S, s);

/// Waits for every source to have its first value before mounting `content`.
///
/// Before all sources are ready, `fallback` is mounted. Once `content` has
/// been mounted it stays alive while sources refresh, so local content state
/// is preserved and fallback does not flash again.
///
/// Sources must be created outside the boundary's content. They are passed in
/// explicitly because the content view is only mounted after the sources are
/// ready.
pub fn loading<S, F, C, VF, VC>(sources: S, fallback: F, content: C) -> impl View
where
    S: AsyncSources,
    F: Fn() -> VF + Send + Sync + 'static,
    C: Fn(S::Ready) -> VC + Send + Sync + 'static,
    VF: View,
    VC: View,
{
    let fallback = Arc::new(fallback);
    let content = Arc::new(content);

    ViewDef::new_scene_list(move || {
        let condition_sources = sources.clone();
        let condition: ReadSignalHandle<usize> = memo(move |ctx| {
            if condition_sources.all_have_value(&ctx) {
                1
            } else {
                0
            }
        });

        let ready = sources.ready();
        let fallback_branch = child_view({
            let fallback = fallback.clone();
            move || fallback()
        });
        let content_branch = child_view({
            let content = content.clone();
            let ready = ready.clone();
            move || content(ready.clone())
        });

        let marker = conditional(condition, vec![fallback_branch, content_branch]);
        bsn_list! {
            SubViewCondition(marker)
        }
    })
}

/// Shows `fallback` when any source has failed, otherwise mounts `content`.
///
/// This boundary does not wait for values. Its content receives the sources so
/// that it can, for example, wrap them in [`loading`]. The fallback receives
/// each source's status handle and a reset operation that retries the failed
/// sources.
///
pub fn errored<S, F, C, VF, VC>(sources: S, fallback: F, content: C) -> impl View
where
    S: AsyncSources,
    F: Fn(S::Statuses, Operation<()>) -> VF + Send + Sync + 'static,
    C: Fn(S) -> VC + Send + Sync + 'static,
    VF: View,
    VC: View,
{
    let fallback = Arc::new(fallback);
    let content = Arc::new(content);

    ViewDef::new_scene_list(move || {
        let condition_sources = sources.clone();
        let condition: ReadSignalHandle<usize> = memo(move |ctx| {
            if condition_sources.any_failed(&ctx) {
                1
            } else {
                0
            }
        });

        let statuses = sources.statuses();
        let reset_sources = sources.clone();
        let reset: Operation<()> = operation(move |_: In<()>, mut signals: SignalQuery| {
            reset_sources.refresh_failed(&mut signals);
        });
        let content_branch = child_view({
            let content = content.clone();
            let sources = sources.clone();
            move || content(sources.clone())
        });
        let fallback_branch = child_view({
            let fallback = fallback.clone();
            let statuses = statuses.clone();
            let reset = reset.clone();
            move || fallback(statuses.clone(), reset.clone())
        });

        let marker = conditional(condition, vec![content_branch, fallback_branch]);
        bsn_list! {
            SubViewCondition(marker)
        }
    })
}

fn child_view<F, V>(factory: F) -> ViewDef
where
    F: Fn() -> V + Send + Sync + 'static,
    V: View,
{
    ViewDef::new(move || {
        let child = subview(factory());
        bsn! {
            SubViewIndex(child)
        }
    })
}

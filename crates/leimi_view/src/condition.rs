use leimi_reactivity::{EffectContext, ReadSignalHandle, SignalHandle};

/// A reactive boolean condition.
///
/// Conditions are evaluated with an [`EffectContext`] so reads performed
/// inside the closure become reactive dependencies.
pub struct Condition {
    evaluate: Box<dyn Fn(&EffectContext) -> bool + Send + Sync>,
}

impl Condition {
    pub fn new<F>(function: F) -> Self
    where
        F: Fn(&EffectContext) -> bool + Send + Sync + 'static,
    {
        Self {
            evaluate: Box::new(function),
        }
    }

    pub fn evaluate(&self, ctx: &EffectContext) -> bool {
        (self.evaluate)(ctx)
    }
}

/// Converts a value into a [`Condition`].
pub trait IntoCondition {
    fn into_condition(self) -> Condition;
}

impl IntoCondition for Condition {
    fn into_condition(self) -> Condition {
        self
    }
}

impl IntoCondition for bool {
    fn into_condition(self) -> Condition {
        Condition::new(move |_| self)
    }
}

impl IntoCondition for SignalHandle<bool> {
    fn into_condition(self) -> Condition {
        Condition::new(move |ctx| *self.get(ctx))
    }
}

impl IntoCondition for ReadSignalHandle<bool> {
    fn into_condition(self) -> Condition {
        Condition::new(move |ctx| *self.get(ctx))
    }
}

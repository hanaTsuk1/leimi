use std::{env, fs, iter::Peekable, path::PathBuf};

use proc_macro::TokenStream;
use proc_macro2::{Delimiter, Group, Ident, Span, TokenStream as TokenStream2, TokenTree};
use quote::{ToTokens, quote, quote_spanned};
use syn::{
    Attribute, Block, Expr, Pat, Stmt, Token,
    parse::Parser,
    punctuated::Punctuated,
    spanned::Spanned,
    visit::{self, Visit},
    visit_mut::{self, VisitMut},
};

/// Builds a view from reactive declarations and a final `bsn!` or
/// `bsn_list!` scene.
///
/// Every `#Name` entry in the BSN scene creates a local `NodeHandle` named
/// `Name` for the view code and automatically inserts a `BindNode` component
/// that binds that handle to the entity.
///
/// Every `>child_view(args)` entry collects a child view and inserts a
/// `SubViewIndex` marker on the current entity. The child view is spawned into
/// that entity after the parent scene has been applied.
///
/// `if` / `else if` / `else` entries are conditional child items. They must be
/// standalone items, separated from sibling items with `--`. Each branch is a
/// single scene item and is mounted or unmounted reactively. The condition
/// accepts `bool`, `SignalHandle<bool>`, `ReadSignalHandle<bool>`, or a closure taking `&EffectContext`.
///
/// `for item in source` entries are list child items. The body is a single
/// scene item. The source decides what the item and optional index bindings
/// are:
///
/// - `source.keyed(key)` is a reactive keyed list. The item is a
///   `ReadSignalHandle<_>`, and `for (item, index)` also receives the current
///   position as a reactive `ReadSignalHandle<usize>`.
/// - `source.indexed()` is a reactive list keyed by position. The item is a
///   `ReadSignalHandle<_>` and the optional index is a plain `usize`.
/// - Any owned `IntoIterator` is a static list. The item and optional index
///   are plain values, and the list is mounted once.
///
/// `field: bind(source)` inside a component patch binds that field to a
/// reactive source. `bind` is an ordinary function exported by `leimi_view`
/// and `leimi`; import it in the same scope as `view!`. The source must be a
/// `SignalHandle` or `ReadSignalHandle` (or another type implementing
/// `ReactiveSource`). The field is left at its template default in the scene
/// and a generated effect calls the imported `bind` function and assigns the
/// converted value. Conversions are resolved by the `BindValue` trait in
/// `leimi_view`. Tuple components accept the same syntax for trailing fields,
/// e.g. `Text(bind(count))`.
///
/// `if condition { Component { ... } ... }` conditionally mounts components
/// on the current entity. Branches may contain multiple components and support
/// `else if` / `else`; each branch may use `bind` fields and different static
/// values. A component type may only be bound once per entity.
#[proc_macro]
pub fn view(input: TokenStream) -> TokenStream {
    match expand_view(input.into()) {
        Ok(tokens) => tokens.into(),
        Err(error) => error.to_compile_error().into(),
    }
}

fn expand_view(input: TokenStream2) -> syn::Result<TokenStream2> {
    let block = syn::parse2::<Block>(quote!({ #input }))?;
    let mut statements = block.stmts;
    let (scene_macro, scene_attrs) = match statements.pop() {
        Some(Stmt::Expr(Expr::Macro(expression_macro), None)) => {
            (expression_macro.mac, expression_macro.attrs)
        }
        Some(Stmt::Macro(statement_macro)) if statement_macro.semi_token.is_none() => {
            (statement_macro.mac, statement_macro.attrs)
        }
        Some(statement) => {
            return Err(syn::Error::new(
                statement.span(),
                "view! must end with an expression",
            ));
        }
        None => {
            return Err(syn::Error::new(
                Span::call_site(),
                "view! must end with a bsn! or bsn_list! scene",
            ));
        }
    };

    let macro_name = scene_macro
        .path
        .segments
        .last()
        .map(|segment| segment.ident.to_string())
        .unwrap_or_default();
    let is_scene_list = match macro_name.as_str() {
        "bsn" => false,
        "bsn_list" => true,
        _ => {
            return Err(syn::Error::new(
                scene_macro.path.span(),
                "view! must end with a bsn! or bsn_list! scene",
            ));
        }
    };

    let runtime = runtime_path();
    let output = expand_recipe(
        &runtime,
        scene_macro,
        scene_attrs,
        is_scene_list,
        statements,
        &[],
    )?;

    let constructor = if is_scene_list {
        quote! { #runtime::ViewDef::new_scene_list }
    } else {
        quote! { #runtime::ViewDef::new }
    };
    let body = output.body;

    Ok(quote! {
        #constructor(move || {
            #body
        })
    })
}

fn expand_recipe(
    runtime: &TokenStream2,
    mut scene_macro: syn::Macro,
    scene_attrs: Vec<Attribute>,
    is_scene_list: bool,
    mut statements: Vec<Stmt>,
    outer_handles: &[Ident],
) -> syn::Result<RecipeOutput> {
    let raw_scene_tokens = scene_macro.tokens.clone();
    let mut binding_extraction = BindingExtraction::default();
    let binding_tokens = if is_scene_list {
        rewrite_scene_list_bindings(runtime, scene_macro.tokens.clone(), &mut binding_extraction)?
    } else {
        rewrite_scene_item_bindings(runtime, scene_macro.tokens.clone(), &mut binding_extraction)?
    };
    let bindings = binding_extraction.bindings;
    let conditional_component_groups =
        std::mem::take(&mut binding_extraction.conditional_component_groups);

    let mut extraction = Extraction::default();
    let tokens = if is_scene_list {
        extract_scene_list(runtime, binding_tokens, true, &mut extraction)?
    } else {
        extract_scene(runtime, binding_tokens, &mut extraction)?
    };

    let mut outer_token_names = Vec::new();
    collect_ident_matches(&raw_scene_tokens, outer_handles, &mut outer_token_names);

    let mut node_names = Vec::new();
    collect_bsn_names(tokens.clone(), &mut node_names)?;
    let node_bindings = node_names
        .iter()
        .enumerate()
        .map(|(index, name)| {
            (
                name.clone(),
                Ident::new(&format!("__leimi_node_{index}"), Span::call_site()),
            )
        })
        .collect::<Vec<_>>();

    let mut handles_in_scope = node_names.clone();
    let mut local_names = node_names.clone();
    for statement in &mut statements {
        rewrite_dsl_statement(statement, &mut handles_in_scope, &local_names)?;
        if let Stmt::Local(local) = statement {
            collect_pat_bindings(&local.pat, &mut local_names);
        }
    }

    let mut captures = Vec::new();
    for name in outer_token_names {
        if !contains_ident(&local_names, &name) {
            add_capture(&mut captures, name);
        }
    }

    let mut capture_locals = local_names.clone();
    for slot in &extraction.slots {
        add_ident_unique(&mut capture_locals, slot.marker().clone());
    }
    for group in &conditional_component_groups {
        for component in &group.components {
            add_ident_unique(&mut capture_locals, component.token.clone());
        }
    }
    let mut component_captures = Vec::new();
    collect_scene_captures(&tokens, &capture_locals, &mut component_captures);
    for capture in &component_captures {
        add_capture(&mut captures, capture.clone());
    }
    let mut component_capture_bindings = TokenStream2::new();
    for capture in &component_captures {
        component_capture_bindings.extend(quote! {
            let #capture = #capture.clone();
        });
    }

    let binding_code = generate_binding_effects(runtime, &bindings, &local_names, &mut captures)?;
    let mut binding_declarations = TokenStream2::new();
    for target in &binding_extraction.targets {
        let handle = binding_handle_ident(*target);
        let marker = binding_marker_ident(*target);
        binding_declarations.extend(quote! {
            let #handle = #runtime::NodeHandle::new();
            let #marker = #runtime::BindNode(#handle.clone());
        });
    }

    let mut conditional_code = TokenStream2::new();
    for (spec_index, slot) in extraction.slots.iter().enumerate() {
        match slot {
            SlotSpec::Conditional(spec) => {
                let mut branch_declarations = TokenStream2::new();
                let mut branch_idents = Vec::with_capacity(spec.arms.len());
                let mut branch_outer_handles = handles_in_scope.clone();
                for handle in outer_handles {
                    add_ident_unique(&mut branch_outer_handles, handle.clone());
                }

                for (arm_index, arm) in spec.arms.iter().enumerate() {
                    let branch_ident = Ident::new(
                        &format!("__leimi_branch_{spec_index}_{arm_index}"),
                        Span::call_site(),
                    );
                    let branch_macro = branch_macro(runtime, arm.body.clone())?;
                    let branch_output = expand_recipe(
                        runtime,
                        branch_macro,
                        Vec::new(),
                        false,
                        Vec::new(),
                        &branch_outer_handles,
                    )?;
                    for capture in &branch_output.captures {
                        if !contains_ident(&local_names, capture) {
                            add_capture(&mut captures, capture.clone());
                        }
                    }
                    let capture_bindings = branch_output.captures.iter().map(|capture| {
                        quote! {
                            let #capture = #capture.clone();
                        }
                    });
                    let branch_body = branch_output.body;
                    branch_declarations.extend(quote! {
                        let #branch_ident = {
                            #(#capture_bindings)*
                            #runtime::ViewDef::new(move || {
                                #branch_body
                            })
                        };
                    });
                    branch_idents.push(branch_ident);
                }

                let mut condition_locals = TokenStream2::new();
                let mut condition_arms = Vec::new();
                for (arm_index, arm) in spec.arms.iter().enumerate() {
                    let Some(condition_expr) = &arm.condition else {
                        continue;
                    };
                    let condition_ident = Ident::new(
                        &format!("__leimi_condition_{spec_index}_{arm_index}"),
                        Span::call_site(),
                    );
                    condition_locals.extend(build_condition_local(
                        runtime,
                        condition_ident.clone(),
                        condition_expr,
                        &local_names,
                        &handles_in_scope,
                        &mut captures,
                    )?);
                    condition_arms.push((arm_index, condition_ident));
                }

                let fallback = spec
                    .arms
                    .last()
                    .filter(|arm| arm.condition.is_none())
                    .map(|_| spec.arms.len() - 1)
                    .unwrap_or(spec.arms.len());
                let mut condition_expression = quote! { #fallback };
                for (arm_index, condition_ident) in condition_arms.into_iter().rev() {
                    condition_expression = quote! {
                        if #condition_ident.evaluate(&ctx) {
                            #arm_index
                        } else {
                            #condition_expression
                        }
                    };
                }
                let condition_handle = Ident::new(
                    &format!("__leimi_condition_handle_{spec_index}"),
                    Span::call_site(),
                );
                let marker = &spec.marker;
                conditional_code.extend(quote! {
                    #condition_locals
                    let #condition_handle = #runtime::memo(move |ctx| {
                        #condition_expression
                    });
                    #branch_declarations
                    let #marker = #runtime::conditional(
                        #condition_handle,
                        vec![#(#branch_idents),*],
                    );
                });
            }
            SlotSpec::List(spec) => {
                let mut item_outer_handles = handles_in_scope.clone();
                for handle in outer_handles {
                    add_ident_unique(&mut item_outer_handles, handle.clone());
                }
                let item_macro = branch_macro(runtime, spec.body.clone())?;
                let item_output = expand_recipe(
                    runtime,
                    item_macro,
                    Vec::new(),
                    false,
                    Vec::new(),
                    &item_outer_handles,
                )?;
                let item_ident = spec.item.as_ref();
                let index_ident = spec.index.as_ref();
                let source_captures = collect_outer_captures(&spec.source, &local_names);
                for capture in &source_captures {
                    if !contains_ident(&local_names, capture) {
                        add_capture(&mut captures, capture.clone());
                    }
                }
                let factory_captures = item_output
                    .captures
                    .iter()
                    .filter(|capture| {
                        let capture = *capture;
                        Some(capture) != item_ident && Some(capture) != index_ident
                    })
                    .cloned()
                    .collect::<Vec<_>>();
                for capture in &factory_captures {
                    if !contains_ident(&local_names, capture) {
                        add_capture(&mut captures, capture.clone());
                    }
                }
                let parent_clone_bindings = factory_captures.iter().map(|capture| {
                    quote! {
                        let #capture = #capture.clone();
                    }
                });
                let item_clone_bindings = factory_captures.iter().map(|capture| {
                    quote! {
                        let #capture = #capture.clone();
                    }
                });
                let item_body = item_output.body;
                let source = &spec.source;
                let marker = &spec.marker;
                let wants_index = index_ident.is_some();
                let item_param = item_ident
                    .map(|ident| quote! { #ident })
                    .unwrap_or_else(|| quote! { _ });
                let index_param = index_ident
                    .map(|ident| quote! { #ident })
                    .unwrap_or_else(|| quote! { _ });
                let item_unused = item_ident
                    .map(|ident| quote! { let _ = &#ident; })
                    .unwrap_or_default();
                let index_unused = index_ident
                    .map(|ident| quote! { let _ = &#ident; })
                    .unwrap_or_default();
                let source_clone = source_captures.iter().map(|capture| {
                    quote! {
                        let #capture = #capture.clone();
                    }
                });
                conditional_code.extend(quote! {
                    let #marker = {
                        #(#source_clone)*
                        #runtime::list_slot(
                            #source,
                            #wants_index,
                            {
                                #(#parent_clone_bindings)*
                                move |#item_param, #index_param| {
                                    #item_unused
                                    #index_unused
                                    #(#item_clone_bindings)*
                                    #runtime::ViewDef::new(move || {
                                        #item_body
                                    })
                                }
                            },
                        )
                    };
                });
            }
        }
    }
    conditional_code.extend(generate_component_bindings(
        runtime,
        &conditional_component_groups,
        &local_names,
        &handles_in_scope,
        &mut captures,
    )?);

    let mut child_statements = TokenStream2::new();
    let mut child_count = 0usize;
    let mut rewrite = RewriteContext {
        runtime,
        node_bindings: &node_bindings,
        handles_in_scope: &handles_in_scope,
        local_names: &local_names,
        child_statements: &mut child_statements,
        child_count: &mut child_count,
        captures: &mut captures,
    };
    scene_macro.tokens = rewrite_bsn_tokens(tokens, &mut rewrite)?;
    let final_expression = Expr::Macro(syn::ExprMacro {
        attrs: scene_attrs,
        mac: scene_macro,
    });

    let mut handle_declarations = TokenStream2::new();
    for (name, hidden) in &node_bindings {
        handle_declarations.extend(quote! {
            #[allow(non_snake_case)]
            let #name = #runtime::NodeHandle::new();
            let #hidden = #name.clone();
        });
    }

    let body = quote! {
        #handle_declarations
        #binding_declarations
        #component_capture_bindings
        #(#statements)*
        #conditional_code
        #child_statements
        #binding_code
        #final_expression
    };

    Ok(RecipeOutput { body, captures })
}

struct RecipeOutput {
    body: TokenStream2,
    captures: Vec<Ident>,
}

fn branch_macro(runtime: &TokenStream2, tokens: TokenStream2) -> syn::Result<syn::Macro> {
    let expression: syn::ExprMacro = syn::parse2(quote! { #runtime::__leimi_bsn! {} })?;
    let mut macro_item = expression.mac;
    macro_item.tokens = tokens;
    Ok(macro_item)
}

fn rewrite_dsl_statement(
    statement: &mut Stmt,
    handles_in_scope: &mut Vec<Ident>,
    local_names: &[Ident],
) -> syn::Result<()> {
    clone_call_arguments(statement, handles_in_scope, local_names);

    match statement {
        Stmt::Local(local) => {
            let local_name = simple_pattern_name(&local.pat);
            let Some(init) = &mut local.init else {
                if let Some(name) = local_name {
                    remove_handle(handles_in_scope, &name);
                }
                return Ok(());
            };
            let Some(method) = dsl_call_method(&init.expr) else {
                if let Some(name) = local_name {
                    remove_handle(handles_in_scope, &name);
                }
                return Ok(());
            };
            if method != "signal"
                && method != "memo"
                && method != "async_memo"
                && method != "context"
                && method != "use_context"
            {
                if let Some(name) = local_name {
                    remove_handle(handles_in_scope, &name);
                }
                return Ok(());
            }
            if method == "memo" || method == "async_memo" {
                let Expr::Call(call) = &mut *init.expr else {
                    return Ok(());
                };
                let _ = wrap_first_closure(&mut call.args, handles_in_scope, local_names)?;
            }
            if let Some(name) = local_name {
                remove_handle(handles_in_scope, &name);
                handles_in_scope.push(name);
            }
        }
        Stmt::Expr(expression, _) => {
            let Some(method) = dsl_call_method(expression) else {
                return Ok(());
            };
            if method != "effect" {
                return Ok(());
            }
            let Expr::Call(call) = expression else {
                return Ok(());
            };
            let _ = wrap_first_closure(&mut call.args, handles_in_scope, local_names)?;
        }
        _ => {}
    }
    Ok(())
}

fn simple_pattern_name(pattern: &Pat) -> Option<Ident> {
    match pattern {
        Pat::Ident(pat_ident) => Some(pat_ident.ident.clone()),
        Pat::Type(pat_type) => simple_pattern_name(&pat_type.pat),
        Pat::Paren(pat_paren) => simple_pattern_name(&pat_paren.pat),
        _ => None,
    }
}

fn remove_handle(handles: &mut Vec<Ident>, name: &Ident) {
    handles.retain(|handle| handle != name);
}

struct CallArgCloner<'a> {
    handles: &'a [Ident],
    locals: &'a [Ident],
    scopes: Vec<Vec<Ident>>,
}

impl<'a> CallArgCloner<'a> {
    fn new(handles: &'a [Ident], locals: &'a [Ident]) -> Self {
        Self {
            handles,
            locals,
            scopes: vec![Vec::new()],
        }
    }

    fn is_bound(&self, name: &Ident) -> bool {
        self.scopes.iter().flatten().any(|bound| bound == name)
    }

    fn clone_argument(&self, argument: &mut Expr) {
        let Expr::Path(path) = argument else {
            return;
        };
        let Some(ident) = simple_ident_path(path) else {
            return;
        };
        if self.is_bound(ident) {
            return;
        }
        if !contains_ident(self.handles, ident)
            && (contains_ident(self.locals, ident)
                || is_uppercase_ident(ident)
                || is_reserved_ident(ident))
        {
            return;
        }

        let cloned = quote! { #ident.clone() };
        if let Ok(cloned) = syn::parse2::<Expr>(cloned) {
            *argument = cloned;
        }
    }

    fn bind_pattern(&mut self, pat: &Pat) {
        if let Some(scope) = self.scopes.last_mut() {
            collect_pat_bindings(pat, scope);
        }
    }
}

impl VisitMut for CallArgCloner<'_> {
    fn visit_expr_call_mut(&mut self, expression: &mut syn::ExprCall) {
        for argument in &mut expression.args {
            self.clone_argument(argument);
        }
        visit_mut::visit_expr_call_mut(self, expression);
    }

    fn visit_expr_method_call_mut(&mut self, expression: &mut syn::ExprMethodCall) {
        for argument in &mut expression.args {
            self.clone_argument(argument);
        }
        visit_mut::visit_expr_method_call_mut(self, expression);
    }

    fn visit_expr_closure_mut(&mut self, expression: &mut syn::ExprClosure) {
        let mut scope = Vec::new();
        for input in &expression.inputs {
            collect_pat_bindings(input, &mut scope);
        }
        self.scopes.push(scope);
        self.visit_expr_mut(&mut expression.body);
        self.scopes.pop();
    }

    fn visit_expr_block_mut(&mut self, expression: &mut syn::ExprBlock) {
        self.scopes.push(Vec::new());
        for statement in &mut expression.block.stmts {
            self.visit_stmt_mut(statement);
        }
        self.scopes.pop();
    }

    fn visit_expr_for_loop_mut(&mut self, expression: &mut syn::ExprForLoop) {
        self.visit_expr_mut(&mut expression.expr);
        let mut scope = Vec::new();
        collect_pat_bindings(&expression.pat, &mut scope);
        self.scopes.push(scope);
        self.visit_block_mut(&mut expression.body);
        self.scopes.pop();
    }

    fn visit_arm_mut(&mut self, arm: &mut syn::Arm) {
        let mut scope = Vec::new();
        collect_pat_bindings(&arm.pat, &mut scope);
        self.scopes.push(scope);
        if let Some((_, guard)) = &mut arm.guard {
            self.visit_expr_mut(guard);
        }
        self.visit_expr_mut(&mut arm.body);
        self.scopes.pop();
    }

    fn visit_stmt_mut(&mut self, statement: &mut Stmt) {
        match statement {
            Stmt::Local(local) => {
                if let Some(init) = &mut local.init {
                    self.visit_expr_mut(&mut init.expr);
                    if let Some((_, diverge)) = &mut init.diverge {
                        self.visit_expr_mut(diverge);
                    }
                }
                self.bind_pattern(&local.pat);
            }
            Stmt::Expr(expression, _) => self.visit_expr_mut(expression),
            Stmt::Macro(_) | Stmt::Item(_) => {}
        }
    }
}

fn clone_call_arguments(statement: &mut Stmt, handles: &[Ident], locals: &[Ident]) {
    let mut cloner = CallArgCloner::new(handles, locals);
    cloner.visit_stmt_mut(statement);
}

fn wrap_first_closure(
    args: &mut Punctuated<Expr, Token![,]>,
    handles_in_scope: &[Ident],
    local_names: &[Ident],
) -> syn::Result<Vec<Ident>> {
    let Some(first) = args.first_mut() else {
        return Ok(Vec::new());
    };
    wrap_closure(first, handles_in_scope, local_names)
}

fn wrap_child_closures(
    args: &mut Punctuated<Expr, Token![,]>,
    handles_in_scope: &[Ident],
    local_names: &[Ident],
) -> syn::Result<()> {
    for argument in args.iter_mut() {
        if matches!(argument, Expr::Closure(_)) {
            wrap_closure(argument, handles_in_scope, local_names)?;
        }
    }
    Ok(())
}

fn wrap_closure(
    expression: &mut Expr,
    handles_in_scope: &[Ident],
    local_names: &[Ident],
) -> syn::Result<Vec<Ident>> {
    // Clone call arguments (handles and outer captures) inside the closure
    // before wrapping.
    // The closure receives its own clones below, so it stays callable multiple
    // times even when a handle is moved into a nested call.
    let mut cloner = CallArgCloner::new(handles_in_scope, local_names);
    cloner.visit_expr_mut(expression);

    let outer_captures = collect_value_outer_captures(expression, local_names);
    let used_handles = collect_used_handles(expression, handles_in_scope, local_names);
    let Expr::Closure(closure) = expression else {
        return Ok(outer_captures);
    };
    let mut closure = closure.clone();
    if closure.capture.is_none() {
        closure.capture = Some(Default::default());
    }
    let binds = used_handles.iter().map(|handle| {
        quote! {
            let #handle = #handle.clone();
        }
    });
    let outer_binds = outer_captures
        .iter()
        .filter(|capture| !contains_ident(&used_handles, capture))
        .map(|capture| {
            quote! {
                let #capture = #capture.clone();
            }
        });
    *expression = syn::parse2(quote! { { #(#binds)* #(#outer_binds)* #closure } })?;
    Ok(outer_captures)
}

fn collect_used_handles(expr: &Expr, handles: &[Ident], local_names: &[Ident]) -> Vec<Ident> {
    // `local_names` contains the handles themselves, so temporarily remove them
    // to let capture analysis report which handles the expression actually
    // uses. Patterns inside the expression (closure parameters, local lets,
    // match arms) are still treated as bindings by the analyzer.
    let mut locals = local_names.to_vec();
    locals.retain(|name| !contains_ident(handles, name));

    let mut used = Vec::new();
    for capture in collect_value_outer_captures(expr, &locals) {
        if contains_ident(handles, &capture) {
            add_ident_unique(&mut used, capture);
        }
    }
    used
}

fn collect_pat_bindings(pat: &Pat, names: &mut Vec<Ident>) {
    struct Collector<'a>(&'a mut Vec<Ident>);

    impl<'ast> Visit<'ast> for Collector<'_> {
        fn visit_pat_ident(&mut self, node: &'ast syn::PatIdent) {
            if !self.0.iter().any(|name| name == &node.ident) {
                self.0.push(node.ident.clone());
            }
            visit::visit_pat_ident(self, node);
        }
    }

    let mut collector = Collector(names);
    collector.visit_pat(pat);
}

fn collect_outer_captures(expr: &Expr, local_names: &[Ident]) -> Vec<Ident> {
    struct BoundIdents {
        names: Vec<Ident>,
    }

    impl<'ast> Visit<'ast> for BoundIdents {
        fn visit_pat_ident(&mut self, node: &'ast syn::PatIdent) {
            if !self.names.iter().any(|name| name == &node.ident) {
                self.names.push(node.ident.clone());
            }
            visit::visit_pat_ident(self, node);
        }
    }

    let mut bound = BoundIdents {
        names: local_names.to_vec(),
    };
    bound.visit_expr(expr);

    struct Captures<'a> {
        bound: &'a [Ident],
        captures: Vec<Ident>,
    }

    impl<'ast> Visit<'ast> for Captures<'_> {
        fn visit_expr_path(&mut self, node: &'ast syn::ExprPath) {
            if let Some(ident) = simple_ident_path(node)
                && !self.bound.iter().any(|name| name == ident)
                && !self.captures.iter().any(|name| name == ident)
                && !is_reserved_ident(ident)
                && !is_uppercase_ident(ident)
            {
                self.captures.push(ident.clone());
            }
            visit::visit_expr_path(self, node);
        }
    }

    let mut captures = Captures {
        bound: &bound.names,
        captures: Vec::new(),
    };
    captures.visit_expr(expr);
    captures.captures
}

fn simple_ident_path(path_expr: &syn::ExprPath) -> Option<&Ident> {
    if path_expr.qself.is_some() || !path_expr.attrs.is_empty() {
        return None;
    }
    if path_expr.path.leading_colon.is_some() || path_expr.path.segments.len() != 1 {
        return None;
    }
    let segment = path_expr.path.segments.first()?;
    if !segment.arguments.is_empty() {
        return None;
    }
    Some(&segment.ident)
}

fn is_reserved_ident(ident: &Ident) -> bool {
    matches!(
        ident.to_string().as_str(),
        "self" | "Self" | "super" | "crate" | "true" | "false"
    )
}

fn is_uppercase_ident(ident: &Ident) -> bool {
    ident
        .to_string()
        .chars()
        .next()
        .is_some_and(|character| character.is_uppercase())
}

fn dsl_call_method(expression: &Expr) -> Option<Ident> {
    let Expr::Call(call) = expression else {
        return None;
    };
    let Expr::Path(function) = &*call.func else {
        return None;
    };
    let path = &function.path;
    if path.leading_colon.is_some() || path.segments.len() != 1 {
        return None;
    }
    let segment = path.segments.first()?;
    if !segment.arguments.is_empty() {
        return None;
    }
    matches!(
        segment.ident.to_string().as_str(),
        "signal" | "memo" | "async_memo" | "effect" | "context" | "use_context"
    )
    .then(|| segment.ident.clone())
}

fn collect_scene_captures(tokens: &TokenStream2, local_names: &[Ident], captures: &mut Vec<Ident>) {
    for token in tokens.clone().into_iter() {
        let TokenTree::Group(group) = token else {
            continue;
        };
        match group.delimiter() {
            Delimiter::Bracket => {
                collect_scene_captures(&group.stream(), local_names, captures);
            }
            Delimiter::Parenthesis | Delimiter::Brace => {
                collect_group_captures(&group, local_names, captures);
            }
            _ => {}
        }
    }
}

fn collect_group_captures(group: &Group, local_names: &[Ident], captures: &mut Vec<Ident>) {
    let sanitized = sanitize_expression_tokens(group.stream());
    match group.delimiter() {
        Delimiter::Parenthesis => {
            if let Ok(expr) = syn::parse2::<Expr>(quote! { (#sanitized) }) {
                for capture in collect_value_outer_captures(&expr, local_names) {
                    add_capture(captures, capture);
                }
                return;
            }
        }
        Delimiter::Brace => {
            let mut parsed = false;
            if let Ok(expr) = syn::parse2::<Expr>(quote! { __LeimiCaptures { #sanitized } }) {
                for capture in collect_value_outer_captures(&expr, local_names) {
                    add_capture(captures, capture);
                }
                parsed = true;
            }
            if let Ok(expr) = syn::parse2::<Expr>(quote! { { #sanitized } }) {
                for capture in collect_value_outer_captures(&expr, local_names) {
                    add_capture(captures, capture);
                }
                parsed = true;
            }
            if parsed {
                return;
            }
        }
        _ => return,
    }

    for token in group.stream().into_iter() {
        if let TokenTree::Group(inner) = token
            && matches!(inner.delimiter(), Delimiter::Parenthesis | Delimiter::Brace)
        {
            collect_group_captures(&inner, local_names, captures);
        }
    }
}

fn sanitize_expression_tokens(tokens: TokenStream2) -> TokenStream2 {
    let mut output = TokenStream2::new();
    let mut iterator = tokens.into_iter().peekable();
    while let Some(token) = iterator.next() {
        if let TokenTree::Punct(punct) = &token
            && punct.as_char() == '#'
            && matches!(iterator.peek(), Some(TokenTree::Ident(_)))
        {
            continue;
        }
        match token {
            TokenTree::Group(group) => {
                let inner = sanitize_expression_tokens(group.stream());
                let mut new_group = Group::new(group.delimiter(), inner);
                new_group.set_span(group.span());
                output.extend(std::iter::once(TokenTree::Group(new_group)));
            }
            other => output.extend(std::iter::once(other)),
        }
    }
    output
}

fn collect_value_outer_captures(expr: &Expr, local_names: &[Ident]) -> Vec<Ident> {
    struct BoundIdents {
        names: Vec<Ident>,
    }

    impl<'ast> Visit<'ast> for BoundIdents {
        fn visit_pat_ident(&mut self, node: &'ast syn::PatIdent) {
            if !self.names.iter().any(|name| name == &node.ident) {
                self.names.push(node.ident.clone());
            }
            visit::visit_pat_ident(self, node);
        }
    }

    let mut bound = BoundIdents {
        names: local_names.to_vec(),
    };
    bound.visit_expr(expr);
    collect_value_captures_with_bound(expr, &bound.names)
}

fn collect_value_captures_with_bound(expr: &Expr, bound: &[Ident]) -> Vec<Ident> {
    struct Captures<'a> {
        bound: &'a [Ident],
        captures: Vec<Ident>,
    }

    impl<'ast> Visit<'ast> for Captures<'_> {
        fn visit_expr_path(&mut self, node: &'ast syn::ExprPath) {
            if let Some(ident) = simple_ident_path(node)
                && !self.bound.iter().any(|name| name == ident)
                && !self.captures.iter().any(|name| name == ident)
                && !is_reserved_ident(ident)
                && !is_uppercase_ident(ident)
            {
                self.captures.push(ident.clone());
            }
            visit::visit_expr_path(self, node);
        }

        fn visit_expr_call(&mut self, node: &'ast syn::ExprCall) {
            // A simple path used as a callee is normally a function item, not
            // an outer value that should be cloned into the recipe.
            if !matches!(
                node.func.as_ref(),
                Expr::Path(path) if simple_ident_path(path).is_some()
            ) {
                self.visit_expr(&node.func);
            }
            for argument in &node.args {
                self.visit_expr(argument);
            }
        }

        fn visit_expr_macro(&mut self, node: &'ast syn::ExprMacro) {
            let tokens = sanitize_expression_tokens(node.mac.tokens.clone());
            let parsed = match node.mac.delimiter {
                syn::MacroDelimiter::Paren(_) => syn::parse2::<Expr>(quote! { (#tokens) }),
                syn::MacroDelimiter::Bracket(_) => syn::parse2::<Expr>(quote! { [#tokens] }),
                syn::MacroDelimiter::Brace(_) => syn::parse2::<Expr>(quote! { { #tokens } }),
            };
            if let Ok(expr) = parsed {
                for capture in collect_value_captures_with_bound(&expr, self.bound) {
                    if !self.captures.iter().any(|name| name == &capture) {
                        self.captures.push(capture);
                    }
                }
            }
        }
    }

    let mut captures = Captures {
        bound,
        captures: Vec::new(),
    };
    captures.visit_expr(expr);
    captures.captures
}

fn collect_bsn_names(tokens: TokenStream2, node_names: &mut Vec<Ident>) -> syn::Result<()> {
    let mut tokens = tokens.into_iter().peekable();
    while let Some(token) = tokens.next() {
        match token {
            TokenTree::Punct(ref punct) if punct.as_char() == '#' => {
                let Some(TokenTree::Ident(_)) = tokens.peek() else {
                    continue;
                };
                let name = match tokens.next() {
                    Some(TokenTree::Ident(name)) => name,
                    _ => unreachable!(),
                };
                if node_names.iter().any(|existing| existing == &name) {
                    return Err(syn::Error::new(
                        name.span(),
                        format!("duplicate BSN name `{name}`"),
                    ));
                }
                node_names.push(name);
            }
            TokenTree::Group(group) if group.delimiter() == Delimiter::Bracket => {
                collect_bsn_names(group.stream(), node_names)?;
            }
            _ => {}
        }
    }
    Ok(())
}

struct RewriteContext<'a> {
    runtime: &'a TokenStream2,
    node_bindings: &'a [(Ident, Ident)],
    handles_in_scope: &'a [Ident],
    local_names: &'a [Ident],
    child_statements: &'a mut TokenStream2,
    child_count: &'a mut usize,
    captures: &'a mut Vec<Ident>,
}

fn rewrite_bsn_tokens(
    tokens: TokenStream2,
    context: &mut RewriteContext<'_>,
) -> syn::Result<TokenStream2> {
    let runtime = context.runtime;
    let node_bindings = context.node_bindings;
    let handles_in_scope = context.handles_in_scope;
    let local_names = context.local_names;
    let mut output = TokenStream2::new();
    let mut tokens = tokens.into_iter().peekable();
    let mut angle_depth = 0usize;
    while let Some(token) = tokens.next() {
        match token {
            TokenTree::Punct(punct) if punct.as_char() == '<' => {
                angle_depth += 1;
                output.extend(std::iter::once(TokenTree::Punct(punct)));
            }
            TokenTree::Punct(punct) if punct.as_char() == '>' => {
                if angle_depth > 0 {
                    angle_depth -= 1;
                    output.extend(std::iter::once(TokenTree::Punct(punct)));
                } else {
                    let (path, mut args) = parse_child_call(&mut tokens, punct.span())?;
                    clone_handle_arguments(&mut args, handles_in_scope)?;
                    wrap_child_closures(&mut args, handles_in_scope, local_names)?;
                    let outer_captures = collect_outer_captures_from_args(&args, local_names);
                    for capture in &outer_captures {
                        add_capture(context.captures, capture.clone());
                    }
                    let child_call = if outer_captures.is_empty() {
                        quote! { #path(#args) }
                    } else {
                        let bindings = outer_captures.iter().map(|capture| {
                            quote! {
                                let #capture = #capture.clone();
                            }
                        });
                        quote! {{ #(#bindings)* #path(#args) }}
                    };
                    let child_ident = Ident::new(
                        &format!("__leimi_child_{}", *context.child_count),
                        Span::call_site(),
                    );
                    *context.child_count += 1;
                    context.child_statements.extend(quote! {
                        let #child_ident = #runtime::subview(#child_call);
                    });
                    output.extend(quote_spanned! { punct.span() =>
                        #runtime::SubViewIndex(#child_ident)
                    });
                }
            }
            TokenTree::Punct(ref punct) if punct.as_char() == '#' => {
                let Some(TokenTree::Ident(_)) = tokens.peek() else {
                    output.extend(std::iter::once(token));
                    continue;
                };
                let name = match tokens.next() {
                    Some(TokenTree::Ident(name)) => name,
                    _ => unreachable!(),
                };
                let Some((_, hidden)) =
                    node_bindings.iter().find(|(existing, _)| existing == &name)
                else {
                    return Err(syn::Error::new(
                        name.span(),
                        format!("failed to find bindings for BSN name `{name}`"),
                    ));
                };
                output.extend(quote! { #punct #name });
                output.extend(quote_spanned! { name.span() => #runtime::BindNode(#hidden) });
            }
            TokenTree::Ident(ident) if ident == "on" => {
                let has_parenthesized_args = matches!(
                    tokens.peek(),
                    Some(TokenTree::Group(group)) if group.delimiter() == Delimiter::Parenthesis
                );
                if !has_parenthesized_args {
                    output.extend(quote! { #ident });
                    continue;
                }
                let Some(TokenTree::Group(group)) = tokens.next() else {
                    unreachable!();
                };
                let parser = Punctuated::<Expr, Token![,]>::parse_terminated;
                let parsed: syn::Result<Punctuated<Expr, Token![,]>> =
                    parser.parse2(group.stream());
                let mut replacement = None;
                if let Ok(mut args) = parsed
                    && matches!(args.first(), Some(Expr::Closure(_)))
                    && let Ok(closure_captures) =
                        wrap_first_closure(&mut args, handles_in_scope, local_names)
                {
                    for capture in closure_captures {
                        add_capture(context.captures, capture);
                    }
                    let mut new_group = Group::new(Delimiter::Parenthesis, quote! { #args });
                    new_group.set_span(group.span());
                    replacement = Some(new_group);
                }
                output.extend(quote! { #ident });
                if let Some(new_group) = replacement {
                    output.extend(std::iter::once(TokenTree::Group(new_group)));
                } else {
                    output.extend(std::iter::once(TokenTree::Group(group)));
                }
            }
            TokenTree::Group(group) if group.delimiter() == Delimiter::Bracket => {
                let tokens = rewrite_bsn_tokens(group.stream(), context)?;
                let mut new_group = Group::new(Delimiter::Bracket, tokens);
                new_group.set_span(group.span());
                output.extend(std::iter::once(TokenTree::Group(new_group)));
            }
            other => output.extend(std::iter::once(other)),
        }
    }
    Ok(output)
}

#[derive(Default)]
struct Extraction {
    slots: Vec<SlotSpec>,
    next_marker: usize,
}

enum SlotSpec {
    Conditional(ConditionalSpec),
    List(Box<ListSpec>),
}

impl SlotSpec {
    fn marker(&self) -> &Ident {
        match self {
            SlotSpec::Conditional(spec) => &spec.marker,
            SlotSpec::List(spec) => &spec.marker,
        }
    }
}

struct ConditionalSpec {
    marker: Ident,
    arms: Vec<ConditionalArm>,
}

struct ConditionalArm {
    condition: Option<Expr>,
    body: TokenStream2,
}

struct ListSpec {
    marker: Ident,
    item: Option<Ident>,
    index: Option<Ident>,
    source: Expr,
    body: TokenStream2,
}

fn extract_scene_list(
    runtime: &TokenStream2,
    tokens: TokenStream2,
    allow_conditionals: bool,
    extraction: &mut Extraction,
) -> syn::Result<TokenStream2> {
    let mut output = TokenStream2::new();
    let mut item = TokenStream2::new();
    let mut iterator = tokens.into_iter().peekable();

    while let Some(token) = iterator.next() {
        let mut separator = None;
        if let TokenTree::Punct(punct) = &token {
            if punct.as_char() == ',' {
                separator = Some(TokenStream2::from(TokenTree::Punct(punct.clone())));
            } else if punct.as_char() == '-'
                && let Some(TokenTree::Punct(next)) = iterator.peek()
                && next.as_char() == '-'
            {
                let next = iterator.next().expect("peeked token disappeared");
                let mut tokens = TokenStream2::new();
                tokens.extend([token.clone(), next]);
                separator = Some(tokens);
            }
        }

        if let Some(separator) = separator {
            let processed = process_scene_list_item(item, runtime, allow_conditionals, extraction)?;
            output.extend(processed);
            output.extend(separator);
            item = TokenStream2::new();
        } else {
            item.extend(std::iter::once(token));
        }
    }

    let processed = process_scene_list_item(item, runtime, allow_conditionals, extraction)?;
    output.extend(processed);
    Ok(output)
}

fn process_scene_list_item(
    item: TokenStream2,
    runtime: &TokenStream2,
    allow_conditionals: bool,
    extraction: &mut Extraction,
) -> syn::Result<TokenStream2> {
    if item.is_empty() {
        return Ok(item);
    }

    let first = item.clone().into_iter().next();
    if let Some(TokenTree::Ident(ref ident)) = first
        && ident == "if"
    {
        if !allow_conditionals {
            return Err(syn::Error::new(
                ident.span(),
                "conditional items are only supported inside `Children` lists or `bsn_list!`",
            ));
        }
        let arms = parse_conditional(item)?;
        let marker = Ident::new(
            &format!("__leimi_condition_marker_{}", extraction.next_marker),
            Span::call_site(),
        );
        extraction.next_marker += 1;
        extraction
            .slots
            .push(SlotSpec::Conditional(ConditionalSpec {
                marker: marker.clone(),
                arms,
            }));
        return Ok(quote! { #runtime::SubViewCondition(#marker) });
    }

    if let Some(TokenTree::Ident(ref ident)) = first
        && ident == "for"
    {
        if !allow_conditionals {
            return Err(syn::Error::new(
                ident.span(),
                "list items are only supported inside `Children` lists or `bsn_list!`",
            ));
        }
        let (bindings, source, body) = parse_list(item)?;
        let marker = Ident::new(
            &format!("__leimi_list_marker_{}", extraction.next_marker),
            Span::call_site(),
        );
        extraction.next_marker += 1;
        extraction.slots.push(SlotSpec::List(Box::new(ListSpec {
            marker: marker.clone(),
            item: bindings.item,
            index: bindings.index,
            source,
            body,
        })));
        return Ok(quote! { #runtime::SubViewList(#marker) });
    }

    extract_scene(runtime, item, extraction)
}

fn extract_scene(
    runtime: &TokenStream2,
    tokens: TokenStream2,
    extraction: &mut Extraction,
) -> syn::Result<TokenStream2> {
    let mut output = TokenStream2::new();
    let mut last_ident: Option<String> = None;

    for token in tokens {
        match token {
            TokenTree::Ident(ident) => {
                if ident == "if" {
                    return Err(syn::Error::new(
                        ident.span(),
                        "`if` must be its own view item; separate sibling items with `--`",
                    ));
                }
                if ident == "for" {
                    return Err(syn::Error::new(
                        ident.span(),
                        "`for` must be its own view item; separate sibling items with `--`",
                    ));
                }
                last_ident = Some(ident.to_string());
                output.extend(std::iter::once(TokenTree::Ident(ident)));
            }
            TokenTree::Group(group) if group.delimiter() == Delimiter::Bracket => {
                let allow_conditionals = last_ident.as_deref() == Some("Children");
                let inner =
                    extract_scene_list(runtime, group.stream(), allow_conditionals, extraction)?;
                let mut new_group = Group::new(Delimiter::Bracket, inner);
                new_group.set_span(group.span());
                output.extend(std::iter::once(TokenTree::Group(new_group)));
            }
            other => output.extend(std::iter::once(other)),
        }
    }

    Ok(output)
}

fn parse_conditional(item: TokenStream2) -> syn::Result<Vec<ConditionalArm>> {
    let mut tokens = item.into_iter().peekable();
    let Some(TokenTree::Ident(if_ident)) = tokens.next() else {
        return Err(syn::Error::new(
            Span::call_site(),
            "expected a conditional item",
        ));
    };
    debug_assert_eq!(if_ident, "if");

    let mut arms = Vec::new();
    loop {
        let mut condition_tokens = TokenStream2::new();
        let mut body = None;
        for token in tokens.by_ref() {
            match token {
                TokenTree::Group(group) if group.delimiter() == Delimiter::Brace => {
                    body = Some(group.stream());
                    break;
                }
                other => condition_tokens.extend(std::iter::once(other)),
            }
        }
        let Some(body) = body else {
            return Err(syn::Error::new(
                if_ident.span(),
                "expected a `{ ... }` body after the conditional expression",
            ));
        };
        let condition: Expr = syn::parse2(condition_tokens)?;
        arms.push(ConditionalArm {
            condition: Some(condition),
            body,
        });

        let is_else = matches!(
            tokens.peek(),
            Some(TokenTree::Ident(ident)) if ident == "else"
        );
        if !is_else {
            break;
        }
        tokens.next();

        let is_else_if = matches!(
            tokens.peek(),
            Some(TokenTree::Ident(ident)) if ident == "if"
        );
        if is_else_if {
            tokens.next();
            continue;
        }

        let Some(TokenTree::Group(group)) = tokens.next() else {
            return Err(syn::Error::new(
                if_ident.span(),
                "expected `if` or `{ ... }` after `else`",
            ));
        };
        if group.delimiter() != Delimiter::Brace {
            return Err(syn::Error::new(
                group.span(),
                "expected `if` or `{ ... }` after `else`",
            ));
        }
        arms.push(ConditionalArm {
            condition: None,
            body: group.stream(),
        });
        break;
    }

    if let Some(token) = tokens.next() {
        return Err(syn::Error::new(
            token.span(),
            "unexpected tokens after the conditional item",
        ));
    }

    for arm in &arms {
        if has_top_level_list_separator(&arm.body) {
            return Err(syn::Error::new(
                Span::call_site(),
                "each conditional branch must contain exactly one scene item",
            ));
        }
    }

    Ok(arms)
}

#[derive(Default)]
struct ListBindings {
    item: Option<Ident>,
    index: Option<Ident>,
}

fn parse_list(item: TokenStream2) -> syn::Result<(ListBindings, Expr, TokenStream2)> {
    let mut tokens = item.into_iter().peekable();
    let Some(TokenTree::Ident(for_ident)) = tokens.next() else {
        return Err(syn::Error::new(Span::call_site(), "expected a list item"));
    };
    debug_assert_eq!(for_ident, "for");

    let mut binding_tokens = TokenStream2::new();
    let mut saw_in = false;
    for token in tokens.by_ref() {
        if let TokenTree::Ident(ident) = &token
            && ident == "in"
        {
            saw_in = true;
            break;
        }
        binding_tokens.extend(std::iter::once(token));
    }
    if !saw_in {
        return Err(syn::Error::new(
            for_ident.span(),
            "expected `in` after the `for` bindings",
        ));
    }
    if binding_tokens.is_empty() {
        return Err(syn::Error::new(
            for_ident.span(),
            "expected a `for` binding before `in`",
        ));
    }
    let pattern = syn::parse::Parser::parse2(syn::Pat::parse_single, binding_tokens)?;
    let bindings = list_bindings_from_pattern(&pattern)?;

    let rest = tokens.collect::<Vec<_>>();
    let Some((body_index, body_group)) =
        rest.iter().enumerate().rev().find_map(|(index, token)| {
            if let TokenTree::Group(group) = token
                && group.delimiter() == Delimiter::Brace
            {
                Some((index, group))
            } else {
                None
            }
        })
    else {
        return Err(syn::Error::new(
            for_ident.span(),
            "expected a `{ ... }` body after the list source",
        ));
    };
    if body_index + 1 != rest.len() {
        return Err(syn::Error::new(
            for_ident.span(),
            "unexpected tokens after the `for` body",
        ));
    }

    let source_tokens = rest[..body_index].iter().cloned().collect::<TokenStream2>();
    if source_tokens.is_empty() {
        return Err(syn::Error::new(
            for_ident.span(),
            "expected a list source expression",
        ));
    }
    let source = syn::parse2::<Expr>(source_tokens)?;
    let body = body_group.stream();
    if has_top_level_list_separator(&body) {
        return Err(syn::Error::new(
            for_ident.span(),
            "the `for` body must be exactly one view item",
        ));
    }
    Ok((bindings, source, body))
}

fn list_bindings_from_pattern(pattern: &Pat) -> syn::Result<ListBindings> {
    fn binding(pattern: &Pat) -> syn::Result<Option<Ident>> {
        match pattern {
            Pat::Ident(ident) if ident.by_ref.is_none() && ident.subpat.is_none() => {
                if ident.mutability.is_some() {
                    return Err(syn::Error::new(
                        pattern.span(),
                        "mutable `for` bindings are not supported",
                    ));
                }
                Ok(Some(ident.ident.clone()))
            }
            Pat::Wild(_) => Ok(None),
            _ => Err(syn::Error::new(
                pattern.span(),
                "expected an identifier or `_`",
            )),
        }
    }

    match pattern {
        Pat::Tuple(tuple) if tuple.elems.len() == 2 => {
            let mut elements = tuple.elems.iter();
            let item = binding(elements.next().expect("tuple has an item"))?;
            let index = binding(elements.next().expect("tuple has an index"))?;
            Ok(ListBindings { item, index })
        }
        other => {
            let item = binding(other).map_err(|_| {
                syn::Error::new(
                    other.span(),
                    "the `for` binding must be `item` or `(item, index)`",
                )
            })?;
            Ok(ListBindings { item, index: None })
        }
    }
}

fn has_top_level_list_separator(tokens: &TokenStream2) -> bool {
    let mut iterator = tokens.clone().into_iter().peekable();
    while let Some(token) = iterator.next() {
        if let TokenTree::Punct(punct) = token {
            if punct.as_char() == ',' {
                return true;
            }
            if punct.as_char() == '-'
                && let Some(TokenTree::Punct(next)) = iterator.peek()
                && next.as_char() == '-'
            {
                return true;
            }
        }
    }
    false
}

fn add_ident_unique(names: &mut Vec<Ident>, name: Ident) {
    if !contains_ident(names, &name) {
        names.push(name);
    }
}

fn add_capture(captures: &mut Vec<Ident>, name: Ident) {
    add_ident_unique(captures, name);
}

fn contains_ident(names: &[Ident], name: &Ident) -> bool {
    names.iter().any(|existing| existing == name)
}

fn collect_path_idents(expr: &Expr, names: &mut Vec<Ident>) {
    struct Collector<'a>(&'a mut Vec<Ident>);

    impl<'ast> Visit<'ast> for Collector<'_> {
        fn visit_expr_path(&mut self, node: &'ast syn::ExprPath) {
            if let Some(ident) = simple_ident_path(node) {
                add_ident_unique(self.0, ident.clone());
            }
            visit::visit_expr_path(self, node);
        }
    }

    let mut collector = Collector(names);
    collector.visit_expr(expr);
}

fn collect_ident_matches(tokens: &TokenStream2, candidates: &[Ident], output: &mut Vec<Ident>) {
    for token in tokens.clone().into_iter() {
        match token {
            TokenTree::Ident(ident) => {
                if contains_ident(candidates, &ident) {
                    add_ident_unique(output, ident);
                }
            }
            TokenTree::Group(group) => {
                collect_ident_matches(&group.stream(), candidates, output);
            }
            _ => {}
        }
    }
}

fn parse_child_call(
    tokens: &mut Peekable<proc_macro2::token_stream::IntoIter>,
    marker_span: Span,
) -> syn::Result<(TokenStream2, Punctuated<Expr, Token![,]>)> {
    let mut path = TokenStream2::new();

    // Allow an optional leading `::`.
    if matches!(tokens.peek(), Some(TokenTree::Punct(punct)) if punct.as_char() == ':') {
        let first = tokens.next().unwrap();
        let Some(TokenTree::Punct(second)) = tokens.next() else {
            return Err(syn::Error::new(marker_span, "expected `::` after `>`"));
        };
        path.extend(quote! { #first #second });
    }

    let Some(TokenTree::Ident(segment)) = tokens.next() else {
        return Err(syn::Error::new(
            marker_span,
            "expected a child view function after `>`",
        ));
    };
    path.extend(quote! { #segment });

    while matches!(tokens.peek(), Some(TokenTree::Punct(punct)) if punct.as_char() == ':') {
        let Some(TokenTree::Punct(first)) = tokens.next() else {
            unreachable!();
        };
        let Some(TokenTree::Punct(second)) = tokens.next() else {
            return Err(syn::Error::new(
                marker_span,
                "expected `::` in child view path",
            ));
        };
        if second.as_char() != ':' {
            return Err(syn::Error::new(
                marker_span,
                "expected `::` in child view path",
            ));
        }
        let Some(TokenTree::Ident(segment)) = tokens.next() else {
            return Err(syn::Error::new(
                marker_span,
                "expected an identifier after `::` in child view path",
            ));
        };
        path.extend(quote! { #first #second #segment });
    }

    let Some(TokenTree::Group(group)) = tokens.next() else {
        return Err(syn::Error::new(
            marker_span,
            "expected child view arguments after `>`",
        ));
    };
    if group.delimiter() != Delimiter::Parenthesis {
        return Err(syn::Error::new(
            group.span(),
            "expected `>` to be followed by a child view function call",
        ));
    }
    let args = Punctuated::<Expr, Token![,]>::parse_terminated.parse2(group.stream())?;
    Ok((path, args))
}

fn clone_handle_arguments(
    args: &mut Punctuated<Expr, Token![,]>,
    handles: &[Ident],
) -> syn::Result<()> {
    for arg in args.iter_mut() {
        clone_handle_paths(arg, handles)?;
    }
    Ok(())
}

fn clone_handle_paths(expression: &mut Expr, handles: &[Ident]) -> syn::Result<()> {
    match expression {
        Expr::Path(path_expr) => {
            let Some(ident) = simple_ident_path(path_expr) else {
                return Ok(());
            };
            if !contains_ident(handles, ident) {
                return Ok(());
            }
            let ident = ident.clone();
            *expression = syn::parse2(quote! { #ident.clone() })?;
        }
        Expr::Tuple(tuple) => {
            for element in &mut tuple.elems {
                clone_handle_paths(element, handles)?;
            }
        }
        Expr::Paren(paren) => clone_handle_paths(&mut paren.expr, handles)?,
        Expr::Array(array) => {
            for element in &mut array.elems {
                clone_handle_paths(element, handles)?;
            }
        }
        Expr::Call(call) => {
            for argument in &mut call.args {
                clone_handle_paths(argument, handles)?;
            }
        }
        Expr::MethodCall(call) => {
            for argument in &mut call.args {
                clone_handle_paths(argument, handles)?;
            }
        }
        _ => {}
    }
    Ok(())
}

fn collect_outer_captures_from_args(
    args: &Punctuated<Expr, Token![,]>,
    local_names: &[Ident],
) -> Vec<Ident> {
    let mut captures = Vec::new();
    for arg in args {
        for capture in collect_outer_captures(arg, local_names) {
            if !captures.iter().any(|existing| existing == &capture) {
                captures.push(capture);
            }
        }
    }
    captures
}

fn runtime_path() -> TokenStream2 {
    if let Some(manifest_dir) = env::var_os("CARGO_MANIFEST_DIR") {
        let manifest_path = PathBuf::from(manifest_dir).join("Cargo.toml");
        if let Ok(manifest) = fs::read_to_string(manifest_path)
            && let Ok(manifest) = manifest.parse::<toml_edit::DocumentMut>()
        {
            for crate_name in ["leimi", "leimi_view"] {
                if has_dependency(&manifest, crate_name) {
                    let ident = Ident::new(crate_name, Span::call_site());
                    return quote! { ::#ident };
                }
            }
        }
    }
    quote! { ::leimi_view }
}

fn has_dependency(manifest: &toml_edit::DocumentMut, name: &str) -> bool {
    ["dependencies", "dev-dependencies", "build-dependencies"]
        .into_iter()
        .any(|section| {
            manifest
                .get(section)
                .and_then(|item| item.as_table())
                .and_then(|table| table.get(name))
                .is_some()
        })
}

#[derive(Default)]
struct BindingExtraction {
    bindings: Vec<Binding>,
    conditional_component_groups: Vec<ConditionalComponentGroup>,
    targets: Vec<usize>,
    next_component: usize,
    next_target: usize,
    next_conditional_component: usize,
    next_component_value: usize,
}

/// One `if` / `else if` / `else` item controlling components on an entity.
struct ConditionalComponentGroup {
    target: Ident,
    arms: Vec<Option<Expr>>,
    components: Vec<ConditionalComponent>,
}

/// One component controlled by the arms of a [`ConditionalComponentGroup`].
struct ConditionalComponent {
    token: Ident,
    component: TokenStream2,
    span: Span,
    /// `None` means this component is absent in that arm.
    arms: Vec<Option<ConditionalComponentArm>>,
}

struct ConditionalComponentArm {
    bindings: Vec<ConditionalFieldBinding>,
    materialized_patch: TokenStream2,
    captures: Vec<Ident>,
}

struct ConditionalFieldBinding {
    field: TokenStream2,
    call: BindCall,
    value_ident: Ident,
    source_ident: Ident,
}

struct ComponentOccurrence {
    key: String,
    conditional: bool,
    has_bind: bool,
    span: Span,
}

struct Binding {
    component_id: usize,
    target: Ident,
    component: TokenStream2,
    field: TokenStream2,
    bind_path: TokenStream2,
    source: TokenStream2,
}

fn binding_handle_ident(id: usize) -> Ident {
    Ident::new(&format!("__leimi_bind_handle_{id}"), Span::call_site())
}

fn binding_marker_ident(id: usize) -> Ident {
    Ident::new(&format!("__leimi_bind_marker_{id}"), Span::call_site())
}

fn build_condition_local(
    runtime: &TokenStream2,
    condition_ident: Ident,
    condition_expr: &Expr,
    local_names: &[Ident],
    handles_in_scope: &[Ident],
    captures: &mut Vec<Ident>,
) -> syn::Result<TokenStream2> {
    let outer_captures = collect_value_outer_captures(condition_expr, local_names);
    for capture in &outer_captures {
        add_capture(captures, capture.clone());
    }

    let (clone_names, constructor) = if let Expr::Path(path) = condition_expr
        && let Some(ident) = simple_ident_path(path)
    {
        let is_local = contains_ident(local_names, ident);
        let is_handle = contains_ident(handles_in_scope, ident);
        let should_clone =
            is_handle || (!is_local && !is_uppercase_ident(ident) && !is_reserved_ident(ident));
        let expression = if should_clone {
            quote! { (#condition_expr).clone() }
        } else {
            quote! { #condition_expr }
        };
        (
            Vec::new(),
            quote! { #runtime::IntoCondition::into_condition(#expression) },
        )
    } else {
        let mut clone_names = Vec::new();
        for capture in &outer_captures {
            add_ident_unique(&mut clone_names, capture.clone());
        }
        let mut used_paths = Vec::new();
        collect_path_idents(condition_expr, &mut used_paths);
        for used in used_paths {
            if let Some(declared) = handles_in_scope.iter().find(|name| *name == &used) {
                add_ident_unique(&mut clone_names, declared.clone());
            }
        }
        let constructor = match condition_expr {
            Expr::Closure(closure) => {
                let mut closure = closure.clone();
                if closure.capture.is_none() {
                    closure.capture = Some(Default::default());
                }
                quote! { #runtime::Condition::new(#closure) }
            }
            _ => {
                quote! { #runtime::IntoCondition::into_condition(#condition_expr) }
            }
        };
        (clone_names, constructor)
    };

    let clone_bindings = clone_names.iter().map(|name| {
        quote! {
            let #name = #name.clone();
        }
    });
    Ok(quote! {
        let #condition_ident = {
            #(#clone_bindings)*
            #constructor
        };
    })
}

fn generate_component_bindings(
    runtime: &TokenStream2,
    groups: &[ConditionalComponentGroup],
    local_names: &[Ident],
    handles_in_scope: &[Ident],
    captures: &mut Vec<Ident>,
) -> syn::Result<TokenStream2> {
    let mut code = TokenStream2::new();
    for (group_index, group) in groups.iter().enumerate() {
        let mut condition_locals = TokenStream2::new();
        let mut condition_arms = Vec::new();
        for (arm_index, condition) in group.arms.iter().enumerate() {
            let Some(condition_expr) = condition else {
                continue;
            };
            let condition_ident = Ident::new(
                &format!("__leimi_component_condition_{group_index}_{arm_index}"),
                Span::call_site(),
            );
            condition_locals.extend(build_condition_local(
                runtime,
                condition_ident.clone(),
                condition_expr,
                local_names,
                handles_in_scope,
                captures,
            )?);
            condition_arms.push((arm_index, condition_ident));
        }
        let fallback = if matches!(group.arms.last(), Some(None)) {
            group.arms.len() - 1
        } else {
            group.arms.len()
        };
        let mut branch_expression = quote! { #fallback };
        for (arm_index, condition_ident) in condition_arms.into_iter().rev() {
            branch_expression = quote! {
                if #condition_ident.evaluate(&ctx) {
                    #arm_index
                } else {
                    #branch_expression
                }
            };
        }
        let branch_handle = Ident::new(
            &format!("__leimi_component_branch_{group_index}"),
            Span::call_site(),
        );
        code.extend(quote! {
            #condition_locals
            let #branch_handle = #runtime::memo(move |ctx| -> usize {
                #branch_expression
            });
        });

        for (component_index, component) in group.components.iter().enumerate() {
            let component_path = &component.component;
            let target = &group.target;
            let token = &component.token;
            let mut source_declarations = TokenStream2::new();
            let mut static_captures = Vec::new();
            let mut arm_codes = Vec::new();

            for (arm_index, arm) in component.arms.iter().enumerate() {
                let arm_code = match arm {
                    None => quote! {
                        __leimi_state.absent::<#component_path>(
                            &mut __leimi_ctx,
                            __leimi_target,
                        );
                    },
                    Some(arm) => {
                        for capture in &arm.captures {
                            add_ident_unique(&mut static_captures, capture.clone());
                        }

                        let mut value_declarations = TokenStream2::new();
                        let mut assignments = TokenStream2::new();
                        for binding in &arm.bindings {
                            let source_expr = syn::parse2::<Expr>(binding.call.source.clone())?;
                            for capture in collect_outer_captures(&source_expr, local_names) {
                                add_capture(captures, capture);
                            }
                            let source_ident = &binding.source_ident;
                            let value_ident = &binding.value_ident;
                            let bind_path = &binding.call.path;
                            let source = &binding.call.source;
                            let field = &binding.field;
                            source_declarations.extend(quote! {
                                let #source_ident = #bind_path((#source).clone());
                            });
                            value_declarations.extend(quote! {
                                let #value_ident = #runtime::BindValue::from_signal(
                                    &__leimi_ctx,
                                    #runtime::ReactiveSource::read(
                                        &#source_ident,
                                        &__leimi_ctx,
                                    ),
                                );
                            });
                            assignments.extend(quote! {
                                __leimi_component.#field = #value_ident;
                            });
                        }

                        let materialized_patch = &arm.materialized_patch;
                        let update_code = if arm.bindings.is_empty() {
                            quote! {}
                        } else {
                            quote! {
                                __leimi_state.update::<#component_path>(
                                    &mut __leimi_ctx,
                                    __leimi_target,
                                    #arm_index,
                                    move |__leimi_component| {
                                        #assignments
                                    },
                                );
                            }
                        };
                        quote! {
                            #value_declarations
                            if __leimi_state.needs_update::<#component_path>(
                                &__leimi_ctx,
                                __leimi_target,
                                #arm_index,
                            ) {
                                #update_code
                            } else {
                                let __leimi_scene = #runtime::__leimi_bsn! {
                                    #materialized_patch
                                };
                                __leimi_state.replace::<#component_path, _>(
                                    &mut __leimi_ctx,
                                    __leimi_target,
                                    #arm_index,
                                    __leimi_scene,
                                );
                            }
                        }
                    }
                };
                arm_codes.push((arm_index, arm_code));
            }

            for capture in &static_captures {
                if !contains_ident(local_names, capture) {
                    add_capture(captures, capture.clone());
                }
            }
            let recipe_capture_bindings =
                static_captures.iter().enumerate().map(|(index, capture)| {
                    let alias = Ident::new(
                        &format!("__leimi_component_capture_{component_index}_{index}"),
                        Span::call_site(),
                    );
                    quote! {
                        let #alias = #capture.clone();
                    }
                });
            let run_capture_bindings =
                static_captures.iter().enumerate().map(|(index, capture)| {
                    let alias = Ident::new(
                        &format!("__leimi_component_capture_{component_index}_{index}"),
                        Span::call_site(),
                    );
                    quote! {
                        let #capture = #alias.clone();
                    }
                });

            let mut branch_code = quote! {
                __leimi_state.absent::<#component_path>(
                    &mut __leimi_ctx,
                    __leimi_target,
                );
            };
            for (arm_index, arm_code) in arm_codes.into_iter().rev() {
                branch_code = quote! {
                    if __leimi_branch == #arm_index {
                        #arm_code
                    } else {
                        #branch_code
                    }
                };
            }

            code.extend(quote! {
                let #token = #runtime::ComponentBindingToken::new();
                #runtime::effect({
                    #source_declarations
                    let #target = #target.clone();
                    let #token = #token.clone();
                    let #branch_handle = #branch_handle.clone();
                    #(#recipe_capture_bindings)*
                    let mut __leimi_state = #runtime::ComponentBindingState::new();
                    move |mut __leimi_ctx| {
                        let __leimi_target = #target.get_entity();
                        if !__leimi_state.prepare::<#component_path>(
                            &__leimi_ctx,
                            __leimi_target,
                            &#token,
                        ) {
                            return;
                        }
                        #(#run_capture_bindings)*
                        let __leimi_branch = *#branch_handle.get(&__leimi_ctx);
                        #branch_code
                    }
                });
            });
        }
    }
    Ok(code)
}

fn generate_binding_effects(
    runtime: &TokenStream2,
    bindings: &[Binding],
    local_names: &[Ident],
    captures: &mut Vec<Ident>,
) -> syn::Result<TokenStream2> {
    let mut groups: Vec<(usize, Vec<&Binding>)> = Vec::new();
    for binding in bindings {
        if let Some((_, group)) = groups
            .iter_mut()
            .find(|(id, _)| *id == binding.component_id)
        {
            group.push(binding);
        } else {
            groups.push((binding.component_id, vec![binding]));
        }
    }

    let mut code = TokenStream2::new();
    for (id, group) in groups {
        let handle = &group[0].target;
        let component = &group[0].component;

        for binding in &group {
            let source = syn::parse2::<Expr>(binding.source.clone())?;
            for capture in collect_outer_captures(&source, local_names) {
                add_capture(captures, capture);
            }
        }

        let mut source_declarations = TokenStream2::new();
        let mut value_declarations = TokenStream2::new();
        let mut assignments = TokenStream2::new();
        for (index, binding) in group.iter().enumerate() {
            let source_ident = Ident::new(
                &format!("__leimi_bind_source_{id}_{index}"),
                Span::call_site(),
            );
            let value = Ident::new(
                &format!("__leimi_bind_value_{id}_{index}"),
                Span::call_site(),
            );
            let bind_path = &binding.bind_path;
            let source = &binding.source;
            let field = &binding.field;
            source_declarations.extend(quote! {
                let #source_ident = #bind_path((#source).clone());
            });
            value_declarations.extend(quote! {
                let #value = #runtime::BindValue::from_signal(
                    &__leimi_ctx,
                    #runtime::ReactiveSource::read(&#source_ident, &__leimi_ctx),
                );
            });
            assignments.extend(quote! {
                __leimi_component.#field = #value;
            });
        }

        code.extend(quote! {
            #runtime::effect({
                #source_declarations
                let #handle = #handle.clone();
                move |mut __leimi_ctx| {
                    #value_declarations
                    __leimi_ctx.set_component::<#component>(
                        #handle.get_entity(),
                        move |__leimi_component| {
                            #assignments
                        },
                    );
                }
            });
        });
    }
    Ok(code)
}

fn rewrite_scene_list_bindings(
    runtime: &TokenStream2,
    tokens: TokenStream2,
    extraction: &mut BindingExtraction,
) -> syn::Result<TokenStream2> {
    let mut output = TokenStream2::new();
    for (item, separator) in split_scene_list_tokens(tokens) {
        let processed = if item_starts_with_branch(&item) {
            item
        } else {
            rewrite_scene_item_bindings(runtime, item, extraction)?
        };
        output.extend(processed);
        if let Some(separator) = separator {
            output.extend(separator);
        }
    }
    Ok(output)
}

fn item_starts_with_branch(item: &TokenStream2) -> bool {
    matches!(
        item.clone().into_iter().next(),
        Some(TokenTree::Ident(ident)) if ident == "if" || ident == "for"
    )
}

fn split_scene_list_tokens(tokens: TokenStream2) -> Vec<(TokenStream2, Option<TokenStream2>)> {
    let mut items = Vec::new();
    let mut item = TokenStream2::new();
    let mut iterator = tokens.into_iter().peekable();

    while let Some(token) = iterator.next() {
        let separator = match &token {
            TokenTree::Punct(punct) if punct.as_char() == ',' => {
                Some(TokenStream2::from(token.clone()))
            }
            TokenTree::Punct(punct)
                if punct.as_char() == '-'
                    && matches!(
                        iterator.peek(),
                        Some(TokenTree::Punct(next)) if next.as_char() == '-'
                    ) =>
            {
                let next = iterator.next().expect("peeked token disappeared");
                let mut separator = TokenStream2::new();
                separator.extend([token.clone(), next]);
                Some(separator)
            }
            _ => None,
        };

        if let Some(separator) = separator {
            items.push((std::mem::take(&mut item), Some(separator)));
        } else {
            item.extend(std::iter::once(token));
        }
    }
    if !item.is_empty() || items.is_empty() {
        items.push((item, None));
    }
    items
}

fn rewrite_scene_item_bindings(
    runtime: &TokenStream2,
    tokens: TokenStream2,
    extraction: &mut BindingExtraction,
) -> syn::Result<TokenStream2> {
    let tokens = tokens.into_iter().collect::<Vec<_>>();
    let mut output = TokenStream2::new();
    let item_name = find_item_name(&tokens);
    let mut target: Option<Ident> = None;
    let mut marker: Option<Ident> = None;
    let mut skip_next_path = false;
    let mut index = 0;
    let mut component_occurrences = Vec::new();

    while index < tokens.len() {
        let token = tokens[index].clone();
        if !skip_next_path
            && let TokenTree::Ident(ident) = &token
            && ident == "if"
        {
            let (arms, consumed) = parse_conditional_component_arms(&tokens[index..])?;
            let target =
                ensure_item_target(extraction, item_name.as_ref(), &mut target, &mut marker);
            let arm_count = arms.len();
            let mut parsed_arms = Vec::with_capacity(arm_count);
            for arm in &arms {
                parsed_arms.push(parse_conditional_component_patches(
                    extraction,
                    arm.body.clone(),
                )?);
            }

            let mut group = ConditionalComponentGroup {
                target,
                arms: arms.iter().map(|arm| arm.condition.clone()).collect(),
                components: Vec::new(),
            };
            let mut component_indexes: Vec<(String, usize)> = Vec::new();
            for (arm_index, patches) in parsed_arms.into_iter().enumerate() {
                let mut seen = Vec::new();
                for patch in patches {
                    let key = patch.component.to_string();
                    if seen.iter().any(|seen: &String| seen == &key) {
                        return Err(syn::Error::new(
                            patch.component.span(),
                            format!(
                                "component `{key}` is bound more than once in one conditional branch"
                            ),
                        ));
                    }
                    seen.push(key.clone());

                    let component_index = if let Some((_, index)) = component_indexes
                        .iter()
                        .find(|(existing, _)| existing == &key)
                    {
                        *index
                    } else {
                        let id = extraction.next_conditional_component;
                        extraction.next_conditional_component += 1;
                        let token =
                            Ident::new(&format!("__leimi_component_token_{id}"), Span::call_site());
                        let span = patch
                            .component
                            .clone()
                            .into_iter()
                            .next()
                            .map_or_else(Span::call_site, |token| token.span());
                        let index = group.components.len();
                        group.components.push(ConditionalComponent {
                            token,
                            component: patch.component.clone(),
                            span,
                            arms: std::iter::repeat_with(|| None).take(arm_count).collect(),
                        });
                        component_indexes.push((key, index));
                        index
                    };
                    group.components[component_index].arms[arm_index] =
                        Some(ConditionalComponentArm {
                            bindings: patch.bindings,
                            materialized_patch: patch.materialized_patch,
                            captures: patch.captures,
                        });
                }
            }
            if group.components.is_empty() {
                return Err(syn::Error::new(
                    ident.span(),
                    "a conditional component must contain at least one component",
                ));
            }
            for component in &group.components {
                component_occurrences.push(ComponentOccurrence {
                    key: component.component.to_string(),
                    conditional: true,
                    has_bind: false,
                    span: component.span,
                });
            }
            for component in &group.components {
                let component_path = &component.component;
                let token = &component.token;
                output.extend(quote! {
                    ~{ #runtime::component_binding_marker::<#component_path>(#token.clone()) }
                });
            }
            extraction.conditional_component_groups.push(group);
            index += consumed;
            continue;
        }
        match token {
            TokenTree::Punct(ref punct) if punct.as_char() == '@' || punct.as_char() == '~' => {
                skip_next_path = true;
                output.extend(std::iter::once(token));
                index += 1;
            }
            TokenTree::Punct(ref punct) if punct.as_char() == '#' => {
                output.extend(std::iter::once(token));
                index += 1;
                if let Some(TokenTree::Ident(_)) = tokens.get(index) {
                    output.extend(std::iter::once(tokens[index].clone()));
                    index += 1;
                }
            }
            TokenTree::Ident(_) => {
                let start = index;
                let end = consume_path(&tokens, start);
                let path = tokens[start..end].iter().cloned().collect::<TokenStream2>();
                if skip_next_path {
                    skip_next_path = false;
                    output.extend(path);
                    if let Some(TokenTree::Group(group)) = tokens.get(end) {
                        output.extend(std::iter::once(TokenTree::Group(group.clone())));
                        index = end + 1;
                    } else {
                        index = end;
                    }
                    continue;
                }
                match tokens.get(end) {
                    Some(TokenTree::Group(group)) if group.delimiter() == Delimiter::Brace => {
                        if let Some((fields, found)) = rewrite_component_fields(group)? {
                            component_occurrences.push(ComponentOccurrence {
                                key: path.to_string(),
                                conditional: false,
                                has_bind: true,
                                span: tokens[start].span(),
                            });
                            let component_id = extraction.next_component;
                            extraction.next_component += 1;
                            let target = ensure_item_target(
                                extraction,
                                item_name.as_ref(),
                                &mut target,
                                &mut marker,
                            );
                            for binding in found {
                                extraction.bindings.push(Binding {
                                    component_id,
                                    target: target.clone(),
                                    component: path.clone(),
                                    field: binding.field.into_token_stream(),
                                    bind_path: binding.call.path,
                                    source: binding.call.source,
                                });
                            }
                            output.extend(path);
                            let mut new_group = Group::new(Delimiter::Brace, fields);
                            new_group.set_span(group.span());
                            output.extend(std::iter::once(TokenTree::Group(new_group)));
                        } else {
                            component_occurrences.push(ComponentOccurrence {
                                key: path.to_string(),
                                conditional: false,
                                has_bind: false,
                                span: tokens[start].span(),
                            });
                            output.extend(path);
                            output.extend(std::iter::once(TokenTree::Group(group.clone())));
                        }
                        index = end + 1;
                    }
                    Some(TokenTree::Group(group))
                        if group.delimiter() == Delimiter::Parenthesis && path_is_type(&path) =>
                    {
                        if let Some(rewritten) = rewrite_tuple_arguments(group)? {
                            component_occurrences.push(ComponentOccurrence {
                                key: path.to_string(),
                                conditional: false,
                                has_bind: true,
                                span: tokens[start].span(),
                            });
                            let component_id = extraction.next_component;
                            extraction.next_component += 1;
                            let target = ensure_item_target(
                                extraction,
                                item_name.as_ref(),
                                &mut target,
                                &mut marker,
                            );
                            for (index, call) in rewritten.found {
                                extraction.bindings.push(Binding {
                                    component_id,
                                    target: target.clone(),
                                    component: path.clone(),
                                    field: TokenStream2::from(TokenTree::Literal(
                                        proc_macro2::Literal::usize_unsuffixed(index),
                                    )),
                                    bind_path: call.path,
                                    source: call.source,
                                });
                            }
                            output.extend(path);
                            if rewritten.has_arguments {
                                let mut new_group =
                                    Group::new(Delimiter::Parenthesis, rewritten.arguments);
                                new_group.set_span(group.span());
                                output.extend(std::iter::once(TokenTree::Group(new_group)));
                            }
                        } else {
                            component_occurrences.push(ComponentOccurrence {
                                key: path.to_string(),
                                conditional: false,
                                has_bind: false,
                                span: tokens[start].span(),
                            });
                            output.extend(path);
                            output.extend(std::iter::once(TokenTree::Group(group.clone())));
                        }
                        index = end + 1;
                    }
                    Some(TokenTree::Group(group)) if group.delimiter() == Delimiter::Bracket => {
                        output.extend(path);
                        let inner =
                            rewrite_scene_list_bindings(runtime, group.stream(), extraction)?;
                        let mut new_group = Group::new(Delimiter::Bracket, inner);
                        new_group.set_span(group.span());
                        output.extend(std::iter::once(TokenTree::Group(new_group)));
                        index = end + 1;
                    }
                    _ => {
                        if path_is_type(&path) {
                            component_occurrences.push(ComponentOccurrence {
                                key: path.to_string(),
                                conditional: false,
                                has_bind: false,
                                span: tokens[start].span(),
                            });
                        }
                        output.extend(path);
                        index = end;
                    }
                }
            }
            TokenTree::Group(group) if group.delimiter() == Delimiter::Bracket => {
                let inner = rewrite_scene_list_bindings(runtime, group.stream(), extraction)?;
                let mut new_group = Group::new(Delimiter::Bracket, inner);
                new_group.set_span(group.span());
                output.extend(std::iter::once(TokenTree::Group(new_group)));
                index += 1;
            }
            other => {
                output.extend(std::iter::once(other));
                index += 1;
            }
        }
    }

    validate_component_occurrences(&component_occurrences)?;
    let mut result = TokenStream2::new();
    if let Some(marker) = marker {
        result.extend(std::iter::once(TokenTree::Ident(marker)));
    }
    result.extend(output);
    Ok(result)
}

fn validate_component_occurrences(occurrences: &[ComponentOccurrence]) -> syn::Result<()> {
    for occurrence in occurrences {
        let same = occurrences
            .iter()
            .filter(|candidate| candidate.key == occurrence.key)
            .collect::<Vec<_>>();
        if same.len() < 2 {
            continue;
        }
        let conditional = same
            .iter()
            .filter(|candidate| candidate.conditional)
            .count();
        let unconditional = same
            .iter()
            .filter(|candidate| !candidate.conditional)
            .collect::<Vec<_>>();
        if conditional > 1 {
            return Err(syn::Error::new(
                occurrence.span,
                format!(
                    "component `{}` is conditionally bound more than once on the same entity",
                    occurrence.key
                ),
            ));
        }
        if conditional == 1 && !unconditional.is_empty() {
            return Err(syn::Error::new(
                occurrence.span,
                format!(
                    "component `{}` is both conditionally and unconditionally declared on the same entity",
                    occurrence.key
                ),
            ));
        }
        if unconditional.len() > 1 && unconditional.iter().any(|candidate| candidate.has_bind) {
            return Err(syn::Error::new(
                occurrence.span,
                format!(
                    "component `{}` is bound more than once on the same entity",
                    occurrence.key
                ),
            ));
        }
    }
    Ok(())
}

fn parse_conditional_component_arms(
    tokens: &[TokenTree],
) -> syn::Result<(Vec<ConditionalArm>, usize)> {
    let Some(TokenTree::Ident(if_ident)) = tokens.first() else {
        return Err(syn::Error::new(
            Span::call_site(),
            "expected a conditional component",
        ));
    };
    debug_assert_eq!(if_ident, "if");

    let mut index = 1;
    let mut arms = Vec::new();
    loop {
        let mut condition_tokens = TokenStream2::new();
        let mut body = None;
        while index < tokens.len() {
            let token = &tokens[index];
            if let TokenTree::Group(group) = token
                && group.delimiter() == Delimiter::Brace
            {
                body = Some(group.stream());
                index += 1;
                break;
            }
            condition_tokens.extend(std::iter::once(token.clone()));
            index += 1;
        }
        let Some(body) = body else {
            return Err(syn::Error::new(
                if_ident.span(),
                "expected a `{ ... }` body after the conditional expression",
            ));
        };
        if condition_tokens.is_empty() {
            return Err(syn::Error::new(
                if_ident.span(),
                "expected a condition before the conditional component body",
            ));
        }
        arms.push(ConditionalArm {
            condition: Some(syn::parse2::<Expr>(condition_tokens)?),
            body,
        });

        if matches!(
            tokens.get(index),
            Some(TokenTree::Ident(ident)) if ident == "else"
        ) {
            index += 1;
            if matches!(
                tokens.get(index),
                Some(TokenTree::Ident(ident)) if ident == "if"
            ) {
                index += 1;
                continue;
            }
            let Some(TokenTree::Group(group)) = tokens.get(index) else {
                return Err(syn::Error::new(
                    if_ident.span(),
                    "expected `if` or `{ ... }` after `else`",
                ));
            };
            if group.delimiter() != Delimiter::Brace {
                return Err(syn::Error::new(
                    group.span(),
                    "expected `if` or `{ ... }` after `else`",
                ));
            }
            arms.push(ConditionalArm {
                condition: None,
                body: group.stream(),
            });
            index += 1;
            break;
        }
        break;
    }

    Ok((arms, index))
}

struct ConditionalComponentPatch {
    component: TokenStream2,
    materialized_patch: TokenStream2,
    bindings: Vec<ConditionalFieldBinding>,
    captures: Vec<Ident>,
}

fn parse_conditional_component_patches(
    extraction: &mut BindingExtraction,
    body: TokenStream2,
) -> syn::Result<Vec<ConditionalComponentPatch>> {
    let tokens = body.into_iter().collect::<Vec<_>>();
    let mut patches = Vec::new();
    let mut index = 0;
    while index < tokens.len() {
        let Some(TokenTree::Ident(_)) = tokens.get(index) else {
            return Err(syn::Error::new(
                tokens[index].span(),
                "expected a component type in the conditional component body",
            ));
        };
        let start = index;
        let end = consume_path(&tokens, start);
        let component = tokens[start..end].iter().cloned().collect::<TokenStream2>();
        let mut bindings = Vec::new();
        let mut captures = Vec::new();
        let mut materialized_patch = component.clone();
        index = end;
        if let Some(TokenTree::Group(group)) = tokens.get(index) {
            index += 1;
            match group.delimiter() {
                Delimiter::Brace => {
                    let segments = split_comma_segments(group.stream());
                    if segments.is_empty() {
                        materialized_patch.extend(std::iter::once(TokenTree::Group(group.clone())));
                    } else {
                        let mut materialized_segments = Vec::with_capacity(segments.len());
                        for segment in segments {
                            if let Some(binding) = parse_bind_field(&segment) {
                                let (value_ident, source_ident) =
                                    next_component_binding_idents(extraction);
                                let field = binding.field.into_token_stream();
                                bindings.push(ConditionalFieldBinding {
                                    field: field.clone(),
                                    call: binding.call,
                                    value_ident: value_ident.clone(),
                                    source_ident,
                                });
                                materialized_segments.push(quote! { #field: #value_ident });
                            } else {
                                collect_named_static_captures(&segment, &mut captures)?;
                                materialized_segments.push(segment);
                            }
                        }
                        let materialized = join_comma_segments(&materialized_segments);
                        let mut new_group = Group::new(Delimiter::Brace, materialized);
                        new_group.set_span(group.span());
                        materialized_patch.extend(std::iter::once(TokenTree::Group(new_group)));
                    }
                }
                Delimiter::Parenthesis if path_is_type(&component) => {
                    let segments = split_comma_segments(group.stream());
                    if segments.is_empty() {
                        materialized_patch.extend(std::iter::once(TokenTree::Group(group.clone())));
                    } else {
                        let mut materialized_segments = Vec::with_capacity(segments.len());
                        let mut first_bound = None;
                        for (field_index, segment) in segments.iter().enumerate() {
                            if let Some(call) = parse_bind_argument(segment) {
                                if first_bound.is_none() {
                                    first_bound = Some(field_index);
                                }
                                let (value_ident, source_ident) =
                                    next_component_binding_idents(extraction);
                                bindings.push(ConditionalFieldBinding {
                                    field: TokenStream2::from(TokenTree::Literal(
                                        proc_macro2::Literal::usize_unsuffixed(field_index),
                                    )),
                                    call,
                                    value_ident: value_ident.clone(),
                                    source_ident,
                                });
                                materialized_segments.push(quote! { #value_ident });
                            } else {
                                if first_bound.is_some() {
                                    return Err(syn::Error::new(
                                        segment.span(),
                                        "tuple component bindings must apply to trailing fields",
                                    ));
                                }
                                collect_tuple_static_captures(segment, &mut captures)?;
                                materialized_segments.push(segment.clone());
                            }
                        }
                        let materialized = join_comma_segments(&materialized_segments);
                        let mut new_group = Group::new(Delimiter::Parenthesis, materialized);
                        new_group.set_span(group.span());
                        materialized_patch.extend(std::iter::once(TokenTree::Group(new_group)));
                    }
                }
                _ => {
                    return Err(syn::Error::new(
                        group.span(),
                        "expected component fields after the component type",
                    ));
                }
            }
        }
        patches.push(ConditionalComponentPatch {
            component,
            materialized_patch,
            bindings,
            captures,
        });
    }
    Ok(patches)
}

fn next_component_binding_idents(extraction: &mut BindingExtraction) -> (Ident, Ident) {
    let id = extraction.next_component_value;
    extraction.next_component_value += 1;
    (
        Ident::new(&format!("__leimi_component_value_{id}"), Span::call_site()),
        Ident::new(&format!("__leimi_component_source_{id}"), Span::call_site()),
    )
}

fn join_comma_segments(segments: &[TokenStream2]) -> TokenStream2 {
    let mut joined = TokenStream2::new();
    for (index, segment) in segments.iter().enumerate() {
        if index > 0 {
            joined.extend(quote! { , });
        }
        joined.extend(segment.clone());
    }
    joined
}

fn collect_named_static_captures(
    segment: &TokenStream2,
    captures: &mut Vec<Ident>,
) -> syn::Result<()> {
    let tokens = segment.clone().into_iter().collect::<Vec<_>>();
    let expression = if matches!(tokens.first(), Some(TokenTree::Ident(_)))
        && matches!(tokens.get(1), Some(TokenTree::Punct(punct)) if punct.as_char() == ':')
    {
        tokens[2..].iter().cloned().collect::<TokenStream2>()
    } else {
        segment.clone()
    };
    collect_expression_captures(&expression, captures)?;
    Ok(())
}

fn collect_tuple_static_captures(
    segment: &TokenStream2,
    captures: &mut Vec<Ident>,
) -> syn::Result<()> {
    collect_expression_captures(segment, captures)
}

fn collect_expression_captures(
    expression: &TokenStream2,
    captures: &mut Vec<Ident>,
) -> syn::Result<()> {
    if let Ok(expression) = syn::parse2::<Expr>(expression.clone()) {
        for capture in collect_value_outer_captures(&expression, &[]) {
            add_ident_unique(captures, capture);
        }
    }
    Ok(())
}

fn find_item_name(tokens: &[TokenTree]) -> Option<Ident> {
    for (index, token) in tokens.iter().enumerate() {
        if matches!(token, TokenTree::Punct(punct) if punct.as_char() == '#')
            && let Some(TokenTree::Ident(name)) = tokens.get(index + 1)
        {
            return Some(name.clone());
        }
    }
    None
}

fn ensure_item_target(
    extraction: &mut BindingExtraction,
    item_name: Option<&Ident>,
    target: &mut Option<Ident>,
    marker: &mut Option<Ident>,
) -> Ident {
    if let Some(target) = target {
        return target.clone();
    }
    let ident = if let Some(name) = item_name {
        name.clone()
    } else {
        let id = extraction.next_target;
        extraction.next_target += 1;
        extraction.targets.push(id);
        *marker = Some(binding_marker_ident(id));
        binding_handle_ident(id)
    };
    *target = Some(ident.clone());
    ident
}

fn consume_path(tokens: &[TokenTree], start: usize) -> usize {
    let mut index = start;
    if !matches!(tokens.get(index), Some(TokenTree::Ident(_))) {
        return start;
    }
    index += 1;
    loop {
        if matches!(tokens.get(index), Some(TokenTree::Punct(punct)) if punct.as_char() == ':')
            && matches!(
                tokens.get(index + 1),
                Some(TokenTree::Punct(punct)) if punct.as_char() == ':'
            )
            && matches!(tokens.get(index + 2), Some(TokenTree::Ident(_)))
        {
            index += 3;
            continue;
        }
        if matches!(tokens.get(index), Some(TokenTree::Punct(punct)) if punct.as_char() == '<') {
            let mut depth = 0usize;
            while index < tokens.len() {
                if let TokenTree::Punct(punct) = &tokens[index] {
                    match punct.as_char() {
                        '<' => depth += 1,
                        '>' => {
                            depth = depth.saturating_sub(1);
                            if depth == 0 {
                                index += 1;
                                break;
                            }
                        }
                        _ => {}
                    }
                }
                index += 1;
            }
            break;
        }
        break;
    }
    index
}

struct BindCall {
    path: TokenStream2,
    source: TokenStream2,
}

struct FieldBinding {
    field: Ident,
    call: BindCall,
}

fn rewrite_component_fields(
    group: &Group,
) -> syn::Result<Option<(TokenStream2, Vec<FieldBinding>)>> {
    let segments = split_comma_segments(group.stream());
    let mut found = Vec::new();
    let mut remaining = Vec::new();

    for segment in segments {
        if let Some(binding) = parse_bind_field(&segment) {
            found.push(binding);
        } else {
            remaining.push(segment);
        }
    }

    if found.is_empty() {
        return Ok(None);
    }

    let mut fields = TokenStream2::new();
    for (index, field) in remaining.into_iter().enumerate() {
        if index > 0 {
            fields.extend(quote! { , });
        }
        fields.extend(field);
    }
    Ok(Some((fields, found)))
}

fn split_comma_segments(tokens: TokenStream2) -> Vec<TokenStream2> {
    let mut segments = Vec::new();
    let mut segment = TokenStream2::new();
    for token in tokens {
        if matches!(&token, TokenTree::Punct(punct) if punct.as_char() == ',') {
            if !segment.is_empty() {
                segments.push(std::mem::take(&mut segment));
            }
        } else {
            segment.extend(std::iter::once(token));
        }
    }
    if !segment.is_empty() {
        segments.push(segment);
    }
    segments
}

fn parse_bind_field(segment: &TokenStream2) -> Option<FieldBinding> {
    let tokens = segment.clone().into_iter().collect::<Vec<_>>();
    let Some(TokenTree::Ident(field)) = tokens.first() else {
        return None;
    };
    if !matches!(tokens.get(1), Some(TokenTree::Punct(punct)) if punct.as_char() == ':') {
        return None;
    }
    let rest = tokens[2..].iter().cloned().collect::<TokenStream2>();
    let call = parse_bind_call(rest)?;
    Some(FieldBinding {
        field: field.clone(),
        call,
    })
}

fn parse_bind_call(tokens: TokenStream2) -> Option<BindCall> {
    let tokens = tokens.into_iter().collect::<Vec<_>>();
    let (group, path_tokens) = tokens.split_last()?;
    let TokenTree::Group(group) = group else {
        return None;
    };
    if group.delimiter() != Delimiter::Parenthesis {
        return None;
    }
    let Some(TokenTree::Ident(name)) = path_tokens.last() else {
        return None;
    };
    if name != "bind" {
        return None;
    }
    let path = path_tokens.iter().cloned().collect::<TokenStream2>();
    syn::parse2::<syn::Path>(path.clone()).ok()?;
    Some(BindCall {
        path,
        source: group.stream(),
    })
}

fn path_is_type(path: &TokenStream2) -> bool {
    path.clone()
        .into_iter()
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .find_map(|token| match token {
            TokenTree::Ident(ident) => Some(ident),
            _ => None,
        })
        .is_some_and(|ident| {
            ident
                .to_string()
                .chars()
                .next()
                .is_some_and(|character| character.is_uppercase())
        })
}

struct TupleRewrite {
    arguments: TokenStream2,
    has_arguments: bool,
    found: Vec<(usize, BindCall)>,
}

fn rewrite_tuple_arguments(group: &Group) -> syn::Result<Option<TupleRewrite>> {
    let segments = split_comma_segments(group.stream());
    let mut found = Vec::new();
    let mut first_bound = None;

    for (index, segment) in segments.iter().enumerate() {
        if let Some(source) = parse_bind_argument(segment) {
            if first_bound.is_none() {
                first_bound = Some(index);
            }
            found.push((index, source));
        } else if first_bound.is_some() {
            return Err(syn::Error::new(
                segment.span(),
                "tuple component bindings must apply to trailing fields",
            ));
        }
    }

    let Some(first_bound) = first_bound else {
        return Ok(None);
    };

    let mut arguments = TokenStream2::new();
    for (index, segment) in segments.iter().take(first_bound).enumerate() {
        if index > 0 {
            arguments.extend(quote! { , });
        }
        arguments.extend(segment.clone());
    }

    Ok(Some(TupleRewrite {
        arguments,
        has_arguments: first_bound > 0,
        found,
    }))
}

fn parse_bind_argument(segment: &TokenStream2) -> Option<BindCall> {
    parse_bind_call(segment.clone())
}

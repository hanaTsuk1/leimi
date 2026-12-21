use std::{env, fs, iter::Peekable, path::PathBuf};

use proc_macro::TokenStream;
use proc_macro2::{Delimiter, Group, Ident, Span, TokenStream as TokenStream2, TokenTree};
use quote::{quote, quote_spanned};
use syn::{
    Attribute, Block, Expr, Pat, Stmt, Token,
    parse::Parser,
    punctuated::Punctuated,
    spanned::Spanned,
    visit::{self, Visit},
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
/// `for item in source.keyed(key)` entries are keyed list child items. The
/// source must be a `KeyedList` (normally from [`KeyedListExt::keyed`]). The
/// body is a single scene item and receives the item as a
/// `ReadSignalHandle<_>`.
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
    let mut extraction = Extraction::default();
    let tokens = if is_scene_list {
        extract_scene_list(runtime, scene_macro.tokens.clone(), true, &mut extraction)?
    } else {
        extract_scene(runtime, scene_macro.tokens.clone(), &mut extraction)?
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
    let mut component_captures = Vec::new();
    collect_scene_captures(&tokens, &capture_locals, &mut component_captures);
    for capture in &component_captures {
        add_capture(&mut captures, capture.clone());
    }
    let mut component_capture_bindings = TokenStream2::new();
    for capture in &component_captures {
        component_capture_bindings.extend(quote! {
            #[allow(unused_variables)]
            let #capture = #capture.clone();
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
                    let outer_captures = collect_value_outer_captures(condition_expr, &local_names);
                    for capture in &outer_captures {
                        add_capture(&mut captures, capture.clone());
                    }

                    let (clone_names, constructor) = if let Expr::Path(path) = condition_expr
                        && let Some(ident) = simple_ident_path(path)
                    {
                        let is_local = contains_ident(&local_names, ident);
                        let is_handle = contains_ident(&handles_in_scope, ident);
                        let should_clone = is_handle
                            || (!is_local
                                && !is_uppercase_ident(ident)
                                && !is_reserved_ident(ident));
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
                            if let Some(declared) =
                                handles_in_scope.iter().find(|name| *name == &used)
                            {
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
                    condition_locals.extend(quote! {
                        let #condition_ident = {
                            #(#clone_bindings)*
                            #constructor
                        };
                    });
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
                let item_ident = &spec.item;
                let source_captures = collect_outer_captures(&spec.source, &local_names);
                for capture in &source_captures {
                    if !contains_ident(&local_names, capture) {
                        add_capture(&mut captures, capture.clone());
                    }
                }
                let factory_captures = item_output
                    .captures
                    .iter()
                    .filter(|capture| *capture != item_ident)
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
                conditional_code.extend(quote! {
                    let #marker = #runtime::keyed_list_slot(
                        #source,
                        {
                            #(#parent_clone_bindings)*
                            move |#item_ident| {
                                let _ = &#item_ident;
                                #(#item_clone_bindings)*
                                #runtime::ViewDef::new(move || {
                                    #item_body
                                })
                            }
                        },
                    );
                });
            }
        }
    }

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
            #[allow(non_snake_case, unused_variables)]
            let #name = #runtime::NodeHandle::new();
            let #hidden = #name.clone();
        });
    }

    let body = quote! {
        #handle_declarations
        #component_capture_bindings
        #(#statements)*
        #conditional_code
        #child_statements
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
            if method != "signal" && method != "memo" {
                if let Some(name) = local_name {
                    remove_handle(handles_in_scope, &name);
                }
                return Ok(());
            }
            if method == "memo" {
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

fn wrap_first_closure(
    args: &mut Punctuated<Expr, Token![,]>,
    handles_in_scope: &[Ident],
    local_names: &[Ident],
) -> syn::Result<Vec<Ident>> {
    let Some(first) = args.first_mut() else {
        return Ok(Vec::new());
    };
    let outer_captures = collect_outer_captures(first, local_names);
    let Expr::Closure(closure) = first else {
        return Ok(outer_captures);
    };
    let mut closure = closure.clone();
    if closure.capture.is_none() {
        closure.capture = Some(Default::default());
    }
    let binds = handles_in_scope.iter().map(|handle| {
        quote! {
            #[allow(unused_variables)]
            let #handle = #handle.clone();
        }
    });
    let outer_binds = outer_captures.iter().map(|capture| {
        quote! {
            #[allow(unused_variables)]
            let #capture = #capture.clone();
        }
    });
    *first = syn::parse2(quote! { { #(#binds)* #(#outer_binds)* #closure } })?;
    Ok(outer_captures)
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
        "signal" | "memo" | "effect"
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
    item: Ident,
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
                "keyed list items are only supported inside `Children` lists or `bsn_list!`",
            ));
        }
        let (item, source, body) = parse_list(item)?;
        let marker = Ident::new(
            &format!("__leimi_list_marker_{}", extraction.next_marker),
            Span::call_site(),
        );
        extraction.next_marker += 1;
        extraction.slots.push(SlotSpec::List(Box::new(ListSpec {
            marker: marker.clone(),
            item,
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

fn parse_list(item: TokenStream2) -> syn::Result<(Ident, Expr, TokenStream2)> {
    let mut tokens = item.into_iter();
    let Some(TokenTree::Ident(for_ident)) = tokens.next() else {
        return Err(syn::Error::new(
            Span::call_site(),
            "expected a keyed list item",
        ));
    };
    debug_assert_eq!(for_ident, "for");

    let Some(TokenTree::Ident(item_ident)) = tokens.next() else {
        return Err(syn::Error::new(
            for_ident.span(),
            "the `for` item binding must be a single identifier",
        ));
    };
    let Some(TokenTree::Ident(in_ident)) = tokens.next() else {
        return Err(syn::Error::new(
            for_ident.span(),
            "expected `in` after the `for` item binding",
        ));
    };
    if in_ident != "in" {
        return Err(syn::Error::new(
            in_ident.span(),
            "expected `in` after the `for` item binding",
        ));
    }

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
            "expected a keyed list source expression",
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
    Ok((item_ident, source, body))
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
        let Expr::Path(path_expr) = arg else {
            continue;
        };
        if !path_expr.attrs.is_empty()
            || path_expr.qself.is_some()
            || path_expr.path.leading_colon.is_some()
            || path_expr.path.segments.len() != 1
        {
            continue;
        }
        let segment = path_expr.path.segments.first().unwrap();
        if !segment.arguments.is_empty() || !handles.iter().any(|handle| handle == &segment.ident) {
            continue;
        }
        let ident = &segment.ident;
        *arg = syn::parse2(quote! { #ident.clone() })?;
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

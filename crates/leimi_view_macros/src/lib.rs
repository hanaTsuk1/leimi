use std::{env, fs, iter::Peekable, path::PathBuf};

use proc_macro::TokenStream;
use proc_macro2::{Delimiter, Group, Ident, Span, TokenStream as TokenStream2, TokenTree};
use quote::{quote, quote_spanned};
use syn::{
    Block, Expr, Pat, Stmt, Token,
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
    let (mut scene_macro, scene_attrs) = match statements.pop() {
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
    let mut node_names = Vec::new();
    collect_bsn_names(scene_macro.tokens.clone(), &mut node_names)?;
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

    let mut child_statements = TokenStream2::new();
    let mut child_count = 0usize;
    scene_macro.tokens = rewrite_bsn_tokens(
        scene_macro.tokens.clone(),
        &runtime,
        &node_bindings,
        &handles_in_scope,
        &local_names,
        &mut child_statements,
        &mut child_count,
    )?;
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
    let constructor = if is_scene_list {
        quote! { #runtime::ViewDef::new_scene_list }
    } else {
        quote! { #runtime::ViewDef::new }
    };

    Ok(quote! {
        #constructor(move || {
            #handle_declarations
            #(#statements)*
            #child_statements
            #final_expression
        })
    })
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
                wrap_first_closure(&mut call.args, handles_in_scope, local_names)?;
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
            wrap_first_closure(&mut call.args, handles_in_scope, local_names)?;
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
) -> syn::Result<()> {
    let Some(first) = args.first_mut() else {
        return Ok(());
    };
    let outer_captures = collect_outer_captures(first, local_names);
    let Expr::Closure(closure) = first else {
        return Ok(());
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
    Ok(())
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

fn rewrite_bsn_tokens(
    tokens: TokenStream2,
    runtime: &TokenStream2,
    node_bindings: &[(Ident, Ident)],
    handles_in_scope: &[Ident],
    local_names: &[Ident],
    child_statements: &mut TokenStream2,
    child_count: &mut usize,
) -> syn::Result<TokenStream2> {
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
                        &format!("__leimi_child_{}", *child_count),
                        Span::call_site(),
                    );
                    *child_count += 1;
                    child_statements.extend(quote! {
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
                if let Ok(mut args) = parser.parse2(group.stream())
                    && matches!(args.first(), Some(Expr::Closure(_)))
                    && wrap_first_closure(&mut args, handles_in_scope, local_names).is_ok()
                {
                    output.extend(quote! { #ident });
                    let mut new_group = Group::new(Delimiter::Parenthesis, quote! { #args });
                    new_group.set_span(group.span());
                    output.extend(std::iter::once(TokenTree::Group(new_group)));
                } else {
                    output.extend(quote! { #ident });
                    output.extend(std::iter::once(TokenTree::Group(group)));
                }
            }
            TokenTree::Group(group) if group.delimiter() == Delimiter::Bracket => {
                let tokens = rewrite_bsn_tokens(
                    group.stream(),
                    runtime,
                    node_bindings,
                    handles_in_scope,
                    local_names,
                    child_statements,
                    child_count,
                )?;
                let mut new_group = Group::new(Delimiter::Bracket, tokens);
                new_group.set_span(group.span());
                output.extend(std::iter::once(TokenTree::Group(new_group)));
            }
            other => output.extend(std::iter::once(other)),
        }
    }
    Ok(output)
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

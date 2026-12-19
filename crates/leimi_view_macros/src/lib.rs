use std::{env, fs, path::PathBuf};

use proc_macro::TokenStream;
use proc_macro2::{Delimiter, Group, Ident, Span, TokenStream as TokenStream2, TokenTree};
use quote::{quote, quote_spanned};
use syn::{Block, Expr, Pat, Stmt, Token, parse::Parser, punctuated::Punctuated, spanned::Spanned};

/// Builds a view from reactive declarations and a final `bsn!` or
/// `bsn_list!` scene.
///
/// Every `#Name` entry in the BSN scene creates a local `NodeHandle` named
/// `Name` for the view code and automatically inserts a `BindNode` component
/// that binds that handle to the entity.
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

    let builder = Ident::new("__leimi_view_builder", Span::call_site());
    let mut handles_in_scope = node_names.clone();
    for statement in &mut statements {
        rewrite_dsl_statement(statement, &builder, &mut handles_in_scope)?;
    }

    scene_macro.tokens = rewrite_bsn_tokens(
        scene_macro.tokens.clone(),
        &runtime,
        &node_bindings,
        &handles_in_scope,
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
        #constructor(move |#builder| {
            #handle_declarations
            #(#statements)*
            #final_expression
        })
    })
}

fn rewrite_dsl_statement(
    statement: &mut Stmt,
    builder: &Ident,
    handles_in_scope: &mut Vec<Ident>,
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
            let Expr::Call(call) = &*init.expr else {
                return Ok(());
            };
            let mut args = call.args.clone();
            if method == "memo" {
                wrap_first_closure(&mut args, handles_in_scope)?;
            }
            init.expr = syn::parse2(quote! { #builder.#method(#args) })?;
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
            let mut args = call.args.clone();
            wrap_first_closure(&mut args, handles_in_scope)?;
            *expression = syn::parse2(quote! { #builder.#method(#args) })?;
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
) -> syn::Result<()> {
    let Some(first) = args.first_mut() else {
        return Ok(());
    };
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
    *first = syn::parse2(quote! { { #(#binds)* #closure } })?;
    Ok(())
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
) -> syn::Result<TokenStream2> {
    let mut output = TokenStream2::new();
    let mut tokens = tokens.into_iter().peekable();
    while let Some(token) = tokens.next() {
        match token {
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
                    && wrap_first_closure(&mut args, handles_in_scope).is_ok()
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
                let tokens =
                    rewrite_bsn_tokens(group.stream(), runtime, node_bindings, handles_in_scope)?;
                let mut new_group = Group::new(Delimiter::Bracket, tokens);
                new_group.set_span(group.span());
                output.extend(std::iter::once(TokenTree::Group(new_group)));
            }
            other => output.extend(std::iter::once(other)),
        }
    }
    Ok(output)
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

//! The attribute half of `mpos-contracts`.
//!
//! Six attributes - `requires`/`ensures`/`invariant` and their `debug_`
//! variants - each expanding to one call into the library. Every decision about
//! *what a violated contract does* lives in `mpos-contracts`, so this crate's
//! only job is to put the tokens where they belong.
//!
//! # Two shapes that are easy to get wrong
//!
//! Both were measured while writing this, and both fail with a macro error that
//! names nothing that is actually wrong:
//!
//! 1. **A `syn::Block` built with `brace_token: Default::default()` has no
//!    span for its braces**, and the expansion emits `let r = {..};` as tokens
//!    that do not parse ("unexpected end of input, expected semicolon"). Every
//!    block here is therefore made with `parse_quote!`, whose braces are real.
//! 2. **A body's tail expression stops being one** the moment a statement
//!    follows it. A postcondition adds statements *after* the body, so the tail
//!    is rewritten to `return expr;` - [`body_with_return`] - or the function
//!    silently returns `()`.
//!
//! # `old()`
//!
//! A postcondition may name an argument's value *on entry*:
//! `#[debug_ensures(*v == old(*v) + 1)]`. Nothing at runtime can recover a value
//! the body already overwrote, so the attribute binds it before the body runs:
//! every `old(expr)` becomes a `let __contract_old_N = expr;` at the top of the
//! function, and the condition is rewritten to use the binding. That is why
//! `old()` is a pseudo-function - it exists in the token stream and is gone by
//! the time the compiler sees it. The library still exports a real `old()` so
//! an expansion that escaped rewriting fails to compile rather than passing.

use proc_macro::TokenStream;
use proc_macro2::TokenStream as TokenStream2;
use quote::{ToTokens, quote};
use syn::visit_mut::{self, VisitMut};
use syn::{Expr, FnArg, ItemFn, Pat, parse_macro_input};

/// What an attribute asserts.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    Requires,
    Ensures,
    Invariant,
}

/// `#[requires(cond, "why")]` - a caller's obligation. **Always checked.**
#[proc_macro_attribute]
pub fn requires(attr: TokenStream, item: TokenStream) -> TokenStream {
    expand(Kind::Requires, false, attr, item)
}

/// `#[debug_requires(cond, "why")]` - a caller's obligation, assertions-on only.
#[proc_macro_attribute]
pub fn debug_requires(attr: TokenStream, item: TokenStream) -> TokenStream {
    expand(Kind::Requires, true, attr, item)
}

/// `#[ensures(cond, "why")]` - a promised result, with `ret` and `old()` in
/// scope. **Always checked.**
#[proc_macro_attribute]
pub fn ensures(attr: TokenStream, item: TokenStream) -> TokenStream {
    expand(Kind::Ensures, false, attr, item)
}

/// `#[debug_ensures(cond, "why")]` - a promised result, assertions-on only.
#[proc_macro_attribute]
pub fn debug_ensures(attr: TokenStream, item: TokenStream) -> TokenStream {
    expand(Kind::Ensures, true, attr, item)
}

/// `#[invariant(cond, "why")]` - a state that must hold here. **Always checked.**
#[proc_macro_attribute]
pub fn invariant(attr: TokenStream, item: TokenStream) -> TokenStream {
    expand(Kind::Invariant, false, attr, item)
}

/// `#[debug_invariant(cond, "why")]` - a state, assertions-on only.
#[proc_macro_attribute]
pub fn debug_invariant(attr: TokenStream, item: TokenStream) -> TokenStream {
    expand(Kind::Invariant, true, attr, item)
}

/// The one expansion all six attributes share.
fn expand(kind: Kind, debug: bool, attr: TokenStream, item: TokenStream) -> TokenStream {
    let mut func = parse_macro_input!(item as ItemFn);
    let (cond, why) = parse_args(attr.into());

    if kind == Kind::Ensures {
        return expand_ensures(debug, func, cond, why);
    }

    // A precondition or an invariant is checked *first*, before the body: that
    // is what makes it a precondition rather than a comment, and it is why the
    // body's tail expression stays where it is - the check is the first
    // statement, so `{ check; body }` is the whole expansion.
    let door = door_call(kind, debug, &cond, &why);
    let stmts = func.block.stmts.clone();
    func.block = Box::new(syn::parse_quote!({ #door; #(#stmts)* }));
    func.into_token_stream().into()
}

/// A postcondition needs the result and the arguments' entry values, so it
/// rewrites the function rather than prepending to it.
fn expand_ensures(
    debug: bool,
    mut func: ItemFn,
    mut cond: TokenStream2,
    why: TokenStream2,
) -> TokenStream {
    let mut snapshot = OldRewriter::default();
    let mut expr: Expr = syn::parse2(cond.clone())
        .unwrap_or_else(|e| panic!("a contract condition is not an expression: {cond} / {e}"));
    snapshot.visit_expr_mut(&mut expr);
    // `ret` in the condition names the returned value; bind it to the local the
    // expansion introduces, so the condition reads as it was written.
    let mut ret = RetRewriter;
    ret.visit_expr_mut(&mut expr);
    cond = quote!(#expr);

    let OldRewriter {
        snapshots, bound, ..
    } = snapshot;
    let renames = rename_args(&mut func.sig, &bound);

    let door = door_call(Kind::Ensures, debug, &cond, &why);
    let body = body_with_return(func.block.stmts.clone());
    // `renames` first: the parameter is now `__contract_arg_v`, and both the
    // snapshot and the body must see it under its own name.
    func.block = Box::new(syn::parse_quote!({
        #(#renames)*
        #(#snapshots)*
        let __contract_ret = { #(#body)* };
        #door;
        __contract_ret
    }));
    func.into_token_stream().into()
}

/// A body's statements with its tail expression turned into `return`.
///
/// A postcondition's expansion adds statements after the body, so the body's
/// last expression is no longer in tail position. Left alone it becomes an
/// unused value and the function returns `()`.
fn body_with_return(mut stmts: Vec<syn::Stmt>) -> Vec<syn::Stmt> {
    // Only a tail expression - a `Stmt::Expr` with **no** semicolon - is the
    // returned value. `*v += 1;` is `Expr(_, Some(_))` and must be left alone;
    // popping it and pushing nothing back is how the body became `{}`.
    match stmts.last() {
        Some(syn::Stmt::Expr(_, None)) => {}
        _ => return stmts,
    }
    let Some(syn::Stmt::Expr(expr, None)) = stmts.pop() else {
        unreachable!("checked above")
    };
    stmts.push(syn::parse_quote!(return #expr;));
    stmts
}

/// Rename a parameter to the binding `old()` takes of it, and hand back the
/// `let original = renamed;` that keeps the body's own uses working.
fn rename_args(sig: &mut syn::Signature, bound: &[String]) -> Vec<TokenStream2> {
    let mut renames = Vec::new();
    for arg in &mut sig.inputs {
        let FnArg::Typed(pat) = arg else { continue };
        let (ident, span) = match &*pat.pat {
            Pat::Ident(id) => (id.ident.clone(), id.ident.span()),
            _ => continue,
        };
        let name = ident.to_string();
        if bound.contains(&name) {
            let tmp = syn::Ident::new(&format!("__contract_arg_{name}"), span);
            // `pat.pat` is a `Box<Pat>` and the field has to be *replaced*:
            // `replace_box` suggests `*pat.pat = ..`, which would assign through
            // the old discriminant instead of swapping the node.
            #[allow(clippy::replace_box)]
            {
                pat.pat = Box::new(syn::parse_quote!(#tmp));
            }
            renames.push(quote!(let #ident = #tmp;));
        }
    }
    renames
}

/// The `mpos_contracts::__*_door!(..)` call.
///
/// The `__*_door!` names are the library's, not the user's: the name a caller
/// writes is the *attribute* on the line above, and a declarative macro of the
/// same name would collide with it.
fn door_call(kind: Kind, debug: bool, cond: &TokenStream2, why: &TokenStream2) -> TokenStream2 {
    let name = match (kind, debug) {
        (Kind::Requires, false) => quote!(__requires_door),
        (Kind::Requires, true) => quote!(__debug_requires_door),
        (Kind::Ensures, false) => quote!(__ensures_door),
        (Kind::Ensures, true) => quote!(__debug_ensures_door),
        (Kind::Invariant, false) => quote!(__invariant_door),
        (Kind::Invariant, true) => quote!(__debug_invariant_door),
    };
    // `::mpos_contracts` for a dependent, `crate` for the library's own
    // tests - `$crate` cannot help across a proc-macro boundary, so the path
    // is written once here and resolved by the crate the expansion lands in.
    if why.is_empty() {
        quote!(::mpos_contracts::#name!(#cond))
    } else {
        quote!(::mpos_contracts::#name!(#cond, #why))
    }
}

/// `cond`, or `cond, "why"`.
fn parse_args(attr: TokenStream2) -> (TokenStream2, TokenStream2) {
    let parser = |input: syn::parse::ParseStream| {
        let cond: Expr = input.parse()?;
        let why = if input.peek(syn::Token![,]) {
            input.parse::<syn::Token![,]>()?;
            if input.is_empty() {
                TokenStream2::new()
            } else {
                let lit: Expr = input.parse()?;
                lit.to_token_stream()
            }
        } else {
            TokenStream2::new()
        };
        Ok((cond.to_token_stream(), why))
    };
    syn::parse::Parser::parse2(parser, attr).unwrap_or_else(|e| {
        let msg = e.to_string();
        (quote!(compile_error!(#msg)), TokenStream2::new())
    })
}

/// Replace a bare `ret` with the local the expansion binds the result to.
struct RetRewriter;

impl VisitMut for RetRewriter {
    fn visit_expr_mut(&mut self, expr: &mut Expr) {
        visit_mut::visit_expr_mut(self, expr);
        let Expr::Path(path) = expr else { return };
        if path.qself.is_none()
            && !path.path.segments.is_empty()
            && path
                .path
                .segments
                .last()
                .map(|s| s.ident == "ret")
                .unwrap_or(false)
        {
            *expr = syn::parse_quote!(__contract_ret);
        }
    }
}

/// Replace every `old(expr)` with a binding taken at function entry.
#[derive(Default)]
struct OldRewriter {
    snapshots: Vec<TokenStream2>,
    bound: Vec<String>,
}

impl VisitMut for OldRewriter {
    fn visit_expr_mut(&mut self, expr: &mut Expr) {
        // Recurse first, so `old(a()) + old(b())` binds both.
        visit_mut::visit_expr_mut(self, expr);
        let Expr::Call(call) = expr else { return };
        let Expr::Path(path) = &*call.func else {
            return;
        };
        let Some(seg) = path.path.segments.last() else {
            return;
        };
        if seg.ident != "old" || call.args.len() != 1 {
            return;
        }
        let inner = call.args.first().unwrap();
        let n = self.snapshots.len();
        let name = syn::Ident::new(&format!("__contract_old_{n}"), seg.ident.span());
        // **The snapshot is of the value, not of the place.** `old(*v)` on a
        // `&mut u32` must record the number, because `v` still points at the
        // same memory after the body - `let snap = *v;` copied, `let snap = v;`
        // would be a second view of the thing that changed. So a dereference is
        // kept and a plain path is copied: both spell "the value at entry".
        self.snapshots.push(quote!(let #name = #inner;));
        // A bare identifier - `old(v)` - is also an argument worth binding, so
        // the body's own uses of it keep meaning the same variable.
        if let Expr::Path(p) = inner
            && let Some(id) = p.path.get_ident()
        {
            let s = id.to_string();
            if !self.bound.contains(&s) {
                self.bound.push(s);
            }
        }
        *expr = syn::parse_quote!(#name);
    }
}

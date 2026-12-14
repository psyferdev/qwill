//! The `#[contract]` attribute: turns an ordinary `impl` block into a contract.
//!
//! ```ignore
//! #[contract(name = "Vault", events("Deposited(address who, amount value)"))]
//! impl Vault {
//!     #[init]            fn setup(ctx: &mut Context<'_>, owner: Address) -> Result<()> { .. }
//!     #[call(payable)]   fn deposit(ctx: &mut Context<'_>) -> Result<()> { .. }
//!     #[call]            fn withdraw(ctx: &mut Context<'_>, to: Address, amount: Amount) -> Result<()> { .. }
//!     #[view]            fn balance_of(ctx: &Context<'_>, who: Address) -> Result<Amount> { .. }
//!     fn helper(..) { .. }   // no attribute: an ordinary function, not callable
//! }
//! ```
//!
//! Generates, on `Vault`:
//! - `dispatch(ctx, input)`: reads the method id (`#[init]` is 0, the others
//!   count up from 1 in order, or `id = N`), decodes the arguments with
//!   `Reader`, refuses coins sent to a method that is not `payable`, runs
//!   the method, and encodes what it returns with `Writer`.
//! - `ABI`: the JSON manifest (see `docs/devs/03-write-a-contract.md`).
//! - for each event `Name(type field, ...)`: `NAME` (its topic: keccak256 of
//!   `Name(type,...)`) and `emit_name(ctx, field, ...)`.
//! - on the VM target (`riscv64im-unknown-none-elf`) only: the `call` entry
//!   point and the `.qwill_abi` ELF section holding `ABI` (turn both off with
//!   `no_export`).
//!
//! Types an argument or result may have, and how they travel:
//!
//! | Rust                | ABI       | Encoding (`abi.rs`)            |
//! |---------------------|-----------|--------------------------------|
//! | `u8`                | `u8`      | one byte                       |
//! | `bool`              | `bool`    | one byte, 0 or 1               |
//! | `u64`               | `u64`     | 8 bytes, big-endian            |
//! | `Amount` / `u128`   | `amount`  | 16 bytes, big-endian           |
//! | `Address`           | `address` | 20 bytes                       |
//! | `Vec<u8>`           | `bytes`   | u32 length, then the bytes     |
//! | `String`            | `string`  | as `bytes`, UTF-8              |
//! | `[u8; 32]`          | `hash`    | as `bytes`, exactly 32         |
//!
//! A method returns `Result<T>` with `T` one of those, a tuple of them, or `()`.

use proc_macro::TokenStream;
use proc_macro2::{Span, TokenStream as Tokens};
use quote::{format_ident, quote};
use sha3::{Digest, Keccak256};
use syn::parse::{Parse, ParseStream};
use syn::punctuated::Punctuated;
use syn::{
    parse_macro_input, Attribute, Error, FnArg, ImplItem, ImplItemFn, ItemImpl, LitInt, LitStr,
    Pat, ReturnType, Token, Type,
};

#[proc_macro_attribute]
pub fn contract(attr: TokenStream, item: TokenStream) -> TokenStream {
    let options = parse_macro_input!(attr as Options);
    let block = parse_macro_input!(item as ItemImpl);
    match expand(options, block) {
        Ok(tokens) => tokens.into(),
        Err(error) => error.to_compile_error().into(),
    }
}

// ── Options: #[contract(name = "..", events("..", ..), no_export)] ─────────

#[derive(Default)]
struct Options {
    name: Option<String>,
    events: Vec<(LitStr, Event)>,
    export: bool,
}

impl Parse for Options {
    fn parse(input: ParseStream) -> syn::Result<Self> {
        let mut options = Options {
            export: true,
            ..Options::default()
        };
        while !input.is_empty() {
            let key: syn::Ident = input.parse()?;
            match key.to_string().as_str() {
                "name" => {
                    input.parse::<Token![=]>()?;
                    options.name = Some(input.parse::<LitStr>()?.value());
                }
                "events" => {
                    let content;
                    syn::parenthesized!(content in input);
                    let list = Punctuated::<LitStr, Token![,]>::parse_terminated(&content)?;
                    for lit in list {
                        let event = Event::parse(&lit)?;
                        options.events.push((lit, event));
                    }
                }
                "no_export" => options.export = false,
                other => {
                    return Err(Error::new(
                        key.span(),
                        format!("unknown option `{other}`: use name, events or no_export"),
                    ))
                }
            }
            if !input.is_empty() {
                input.parse::<Token![,]>()?;
            }
        }
        Ok(options)
    }
}

// ── Types ───────────────────────────────────────────────────────────────

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Kind {
    U8,
    Bool,
    U64,
    Amount,
    Address,
    Bytes,
    Str,
    Hash,
}

impl Kind {
    fn abi(self) -> &'static str {
        match self {
            Kind::U8 => "u8",
            Kind::Bool => "bool",
            Kind::U64 => "u64",
            Kind::Amount => "amount",
            Kind::Address => "address",
            Kind::Bytes => "bytes",
            Kind::Str => "string",
            Kind::Hash => "hash",
        }
    }

    fn from_abi(name: &str) -> Option<Self> {
        Some(match name {
            "u8" => Kind::U8,
            "bool" => Kind::Bool,
            "u64" => Kind::U64,
            "amount" => Kind::Amount,
            "address" => Kind::Address,
            "bytes" => Kind::Bytes,
            "string" => Kind::Str,
            "hash" => Kind::Hash,
            _ => return None,
        })
    }

    fn of(ty: &Type) -> syn::Result<Self> {
        let bad = || {
            Error::new_spanned(
                ty,
                "a contract argument or result must be u8, bool, u64, Amount/u128, Address, \
                 Vec<u8>, String or [u8; 32]",
            )
        };
        match ty {
            Type::Array(array) => {
                let is_u8 = matches!(&*array.elem, Type::Path(p) if p.path.is_ident("u8"));
                let is_32 = matches!(&array.len, syn::Expr::Lit(syn::ExprLit { lit: syn::Lit::Int(n), .. }) if n.base10_digits() == "32");
                if is_u8 && is_32 {
                    Ok(Kind::Hash)
                } else {
                    Err(bad())
                }
            }
            Type::Path(path) => {
                let last = path.path.segments.last().ok_or_else(bad)?;
                Ok(match last.ident.to_string().as_str() {
                    "u8" => Kind::U8,
                    "bool" => Kind::Bool,
                    "u64" => Kind::U64,
                    "u128" | "Amount" => Kind::Amount,
                    "Address" => Kind::Address,
                    "String" => Kind::Str,
                    "Vec" => Kind::Bytes,
                    _ => return Err(bad()),
                })
            }
            _ => Err(bad()),
        }
    }

    /// Reads one value of this kind from `args` (a `Reader`).
    fn read(self) -> Tokens {
        match self {
            Kind::U8 => quote!(args.byte()?),
            Kind::Bool => quote!(args.byte()? != 0),
            Kind::U64 => quote!(args.number()?),
            Kind::Amount => quote!(args.amount()?),
            Kind::Address => quote!(args.address()?),
            Kind::Bytes => quote!(args.bytes()?.to_vec()),
            Kind::Str => quote!(
                ::qwill_sdk::__private::String::from_utf8(args.bytes()?.to_vec())
                    .map_err(|_| ::qwill_sdk::Error::BadInput)?
            ),
            Kind::Hash => {
                quote!(<[u8; 32]>::try_from(args.bytes()?)
                    .map_err(|_| ::qwill_sdk::Error::BadInput)?)
            }
        }
    }

    /// Appends `value` to `out` (a `Writer`).
    fn write(self, value: Tokens) -> Tokens {
        match self {
            Kind::U8 => quote!(out = out.byte(#value);),
            Kind::Bool => quote!(out = out.byte(u8::from(#value));),
            Kind::U64 => quote!(out = out.number(#value);),
            Kind::Amount => quote!(out = out.amount(#value);),
            Kind::Address => quote!(out = out.address(#value);),
            Kind::Bytes | Kind::Hash => quote!(out = out.bytes(&#value[..]);),
            Kind::Str => quote!(out = out.bytes(#value.as_bytes());),
        }
    }

    fn rust(self) -> Tokens {
        match self {
            Kind::U8 => quote!(u8),
            Kind::Bool => quote!(bool),
            Kind::U64 => quote!(u64),
            Kind::Amount => quote!(::qwill_sdk::Amount),
            Kind::Address => quote!(::qwill_sdk::Address),
            Kind::Bytes => quote!(::qwill_sdk::__private::Vec<u8>),
            Kind::Str => quote!(::qwill_sdk::__private::String),
            Kind::Hash => quote!([u8; 32]),
        }
    }
}

// ── Events: "Name(type field, type field)" ──────────────────────────────

struct Event {
    name: String,
    fields: Vec<(String, Kind)>,
}

impl Event {
    fn parse(lit: &LitStr) -> syn::Result<Self> {
        let text = lit.value();
        let bad = |why: &str| Error::new(lit.span(), format!("event `{text}`: {why}"));
        let open = text
            .find('(')
            .ok_or_else(|| bad("write it as Name(type field, ...)"))?;
        let name = text[..open].trim().to_string();
        if name.is_empty() || !name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') {
            return Err(bad("the name must be letters, digits and _"));
        }
        let inner = text[open + 1..]
            .strip_suffix(')')
            .ok_or_else(|| bad("missing the closing )"))?;
        let mut fields = Vec::new();
        for part in inner.split(',').map(str::trim).filter(|p| !p.is_empty()) {
            let mut words = part.split_whitespace();
            let (Some(ty), Some(field), None) = (words.next(), words.next(), words.next()) else {
                return Err(bad("each field is `type name`, like `address who`"));
            };
            let kind = Kind::from_abi(ty).ok_or_else(|| {
                bad("types are u8, bool, u64, amount, address, bytes, string, hash")
            })?;
            fields.push((field.to_string(), kind));
        }
        Ok(Self { name, fields })
    }

    /// `Name(type,type)`: what the topic is the hash of.
    fn signature(&self) -> String {
        let types: Vec<&str> = self.fields.iter().map(|(_, k)| k.abi()).collect();
        format!("{}({})", self.name, types.join(","))
    }

    fn topic(&self) -> [u8; 32] {
        Keccak256::digest(self.signature().as_bytes()).into()
    }
}

// ── Methods ─────────────────────────────────────────────────────────────

#[derive(Clone, Copy, PartialEq, Eq)]
enum Role {
    Init,
    Call,
    View,
}

struct Method {
    ident: syn::Ident,
    role: Role,
    payable: bool,
    id: u8,
    args: Vec<(syn::Ident, Kind)>,
    returns: Vec<Kind>,
}

/// Takes the method's `#[init]`/`#[call(..)]`/`#[view]` off it and says what
/// it was. `None` for an ordinary function.
fn take_role(func: &mut ImplItemFn) -> syn::Result<Option<(Role, bool, Option<u8>)>> {
    let mut found = None;
    let mut kept: Vec<Attribute> = Vec::new();
    for attr in func.attrs.drain(..) {
        let role = if attr.path().is_ident("init") {
            Role::Init
        } else if attr.path().is_ident("call") {
            Role::Call
        } else if attr.path().is_ident("view") {
            Role::View
        } else {
            kept.push(attr);
            continue;
        };
        if found.is_some() {
            return Err(Error::new_spanned(
                &attr,
                "one of #[init], #[call] or #[view] per method",
            ));
        }
        let (mut payable, mut id) = (false, None);
        if let syn::Meta::List(_) = &attr.meta {
            attr.parse_nested_meta(|meta| {
                if meta.path.is_ident("payable") {
                    payable = true;
                    Ok(())
                } else if meta.path.is_ident("id") {
                    let lit: LitInt = meta.value()?.parse()?;
                    id = Some(lit.base10_parse::<u8>()?);
                    Ok(())
                } else {
                    Err(meta.error("use payable or id = N"))
                }
            })?;
        }
        if payable && role == Role::View {
            return Err(Error::new_spanned(&attr, "a view cannot take coins"));
        }
        found = Some((role, payable, id));
    }
    func.attrs = kept;
    Ok(found)
}

fn method(func: &ImplItemFn, role: Role, payable: bool, id: u8) -> syn::Result<Method> {
    let sig = &func.sig;
    let mut inputs = sig.inputs.iter();
    match inputs.next() {
        Some(FnArg::Typed(first)) => {
            let ok = match &*first.ty {
                Type::Reference(r) => {
                    let mutable = r.mutability.is_some();
                    let named = matches!(&*r.elem, Type::Path(p) if p.path.segments.last().is_some_and(|s| s.ident == "Context"));
                    named && (mutable == (role != Role::View))
                }
                _ => false,
            };
            if !ok {
                let want = if role == Role::View {
                    "a view's first argument is `ctx: &Context<'_>`"
                } else {
                    "the first argument is `ctx: &mut Context<'_>`"
                };
                return Err(Error::new_spanned(&first.ty, want));
            }
        }
        _ => {
            return Err(Error::new_spanned(
                sig,
                "a contract method is an associated function taking the Context first (no self)",
            ))
        }
    }
    let mut args = Vec::new();
    for input in inputs {
        let FnArg::Typed(typed) = input else {
            return Err(Error::new_spanned(input, "no self"));
        };
        let Pat::Ident(name) = &*typed.pat else {
            return Err(Error::new_spanned(&typed.pat, "name each argument"));
        };
        args.push((name.ident.clone(), Kind::of(&typed.ty)?));
    }
    let returns = match &sig.output {
        ReturnType::Default => {
            return Err(Error::new_spanned(
                sig,
                "a contract method returns Result<..>",
            ))
        }
        ReturnType::Type(_, ty) => result_kinds(ty)?,
    };
    if role == Role::Init && !returns.is_empty() {
        return Err(Error::new_spanned(
            &sig.output,
            "#[init] returns Result<()>",
        ));
    }
    Ok(Method {
        ident: sig.ident.clone(),
        role,
        payable,
        id,
        args,
        returns,
    })
}

/// The kinds inside `Result<T>`: none for `()`, one, or a tuple's.
fn result_kinds(ty: &Type) -> syn::Result<Vec<Kind>> {
    let bad = || Error::new_spanned(ty, "return Result<T> (the qwill_sdk Result)");
    let Type::Path(path) = ty else {
        return Err(bad());
    };
    let last = path.path.segments.last().ok_or_else(bad)?;
    if last.ident != "Result" {
        return Err(bad());
    }
    let syn::PathArguments::AngleBracketed(generics) = &last.arguments else {
        return Err(bad());
    };
    let Some(syn::GenericArgument::Type(inner)) = generics.args.first() else {
        return Err(bad());
    };
    match inner {
        Type::Tuple(tuple) => tuple.elems.iter().map(Kind::of).collect(),
        other => Ok(vec![Kind::of(other)?]),
    }
}

// ── The manifest ────────────────────────────────────────────────────────

fn json_string(text: &str) -> String {
    let mut out = String::from("\"");
    for c in text.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn manifest(name: &str, methods: &[Method], events: &[Event]) -> String {
    let methods: Vec<String> = methods
        .iter()
        .map(|m| {
            let args: Vec<String> = m
                .args
                .iter()
                .map(|(n, k)| {
                    format!(
                        "{{\"name\":{},\"type\":\"{}\"}}",
                        json_string(&n.to_string()),
                        k.abi()
                    )
                })
                .collect();
            let returns: Vec<String> = m.returns.iter().map(|k| format!("\"{}\"", k.abi())).collect();
            let kind = match m.role {
                Role::Init => "init",
                Role::Call => "call",
                Role::View => "view",
            };
            format!(
                "{{\"id\":{},\"name\":{},\"kind\":\"{kind}\",\"payable\":{},\"args\":[{}],\"returns\":[{}]}}",
                m.id,
                json_string(&m.ident.to_string()),
                m.payable,
                args.join(","),
                returns.join(",")
            )
        })
        .collect();
    let events: Vec<String> = events
        .iter()
        .map(|e| {
            let fields: Vec<String> = e
                .fields
                .iter()
                .map(|(n, k)| format!("{{\"name\":{},\"type\":\"{}\"}}", json_string(n), k.abi()))
                .collect();
            format!(
                "{{\"name\":{},\"signature\":{},\"topic\":\"{}\",\"fields\":[{}]}}",
                json_string(&e.name),
                json_string(&e.signature()),
                hex(&e.topic()),
                fields.join(",")
            )
        })
        .collect();
    format!(
        "{{\"qwill_abi\":1,\"name\":{},\"methods\":[{}],\"events\":[{}]}}",
        json_string(name),
        methods.join(","),
        events.join(",")
    )
}

// ── Putting it together ─────────────────────────────────────────────────

fn snake(name: &str) -> String {
    let mut out = String::new();
    for (i, c) in name.chars().enumerate() {
        if c.is_ascii_uppercase() && i > 0 {
            out.push('_');
        }
        out.push(c.to_ascii_lowercase());
    }
    out
}

fn expand(options: Options, mut block: ItemImpl) -> syn::Result<Tokens> {
    if block.trait_.is_some() {
        return Err(Error::new_spanned(
            &block,
            "#[contract] goes on `impl Name { .. }`",
        ));
    }
    let self_ty = block.self_ty.clone();
    let type_name = match &*self_ty {
        Type::Path(p) => p.path.segments.last().map(|s| s.ident.to_string()),
        _ => None,
    }
    .ok_or_else(|| Error::new_spanned(&self_ty, "#[contract] goes on a named type"))?;
    let name = options.name.clone().unwrap_or(type_name);

    // Collect the methods, numbering them.
    let mut methods = Vec::new();
    let mut next_id: u8 = 1;
    for item in &mut block.items {
        let ImplItem::Fn(func) = item else { continue };
        let Some((role, payable, id)) = take_role(func)? else {
            continue;
        };
        let id = match (role, id) {
            (Role::Init, Some(0) | None) => 0,
            (Role::Init, Some(_)) => {
                return Err(Error::new_spanned(&func.sig, "#[init] is always method 0"))
            }
            (_, Some(0)) => return Err(Error::new_spanned(&func.sig, "id 0 is #[init]'s")),
            (_, Some(id)) => id,
            (_, None) => {
                let id = next_id;
                next_id = next_id
                    .checked_add(1)
                    .ok_or_else(|| Error::new_spanned(&func.sig, "too many methods (255)"))?;
                id
            }
        };
        next_id = next_id.max(id.saturating_add(1));
        methods.push(method(func, role, payable, id)?);
    }
    for (i, a) in methods.iter().enumerate() {
        if methods[..i].iter().any(|b| b.id == a.id) {
            return Err(Error::new(
                a.ident.span(),
                format!("two methods have id {}", a.id),
            ));
        }
    }

    // dispatch
    let arms = methods.iter().map(|m| {
        let id = m.id;
        let ident = &m.ident;
        let names: Vec<_> = m.args.iter().map(|(n, _)| n).collect();
        let reads = m.args.iter().map(|(n, k)| {
            let read = k.read();
            quote!(let #n = #read;)
        });
        let guard = if m.payable {
            quote!()
        } else {
            quote!(if !ctx.values().is_empty() {
                return Err(::qwill_sdk::Error::NotPayable);
            })
        };
        let call = if m.role == Role::View {
            quote!(Self::#ident(&*ctx, #(#names),*)?)
        } else {
            quote!(Self::#ident(ctx, #(#names),*)?)
        };
        let encode = match m.returns.len() {
            0 => quote!({ let () = #call; }),
            1 => {
                let write = m.returns[0].write(quote!(result));
                quote!({ let result = #call; #write })
            }
            n => {
                let parts: Vec<_> = (0..n).map(|i| format_ident!("r{}", i)).collect();
                let writes = m
                    .returns
                    .iter()
                    .zip(&parts)
                    .map(|(k, p)| k.write(quote!(#p)));
                quote!({ let (#(#parts),*) = #call; #(#writes)* })
            }
        };
        quote! {
            #id => {
                #(#reads)*
                args.end()?;
                #guard
                let mut out = ::qwill_sdk::Writer::new();
                #encode
                Ok(out.finish())
            }
        }
    });

    // events
    let event_items = options.events.iter().map(|(lit, event)| {
        let topic = event.topic();
        let constant = syn::Ident::new(&event.name.to_ascii_uppercase(), lit.span());
        let emitter = format_ident!("emit_{}", snake(&event.name));
        let params = event.fields.iter().map(|(n, k)| {
            let n = syn::Ident::new(n, lit.span());
            let t = k.rust();
            quote!(#n: #t)
        });
        let writes = event.fields.iter().map(|(n, k)| {
            let n = syn::Ident::new(n, lit.span());
            k.write(quote!(#n))
        });
        let doc = format!("The topic of `{}`: keccak256 of its signature.", event.signature());
        quote! {
            #[doc = #doc]
            pub const #constant: [u8; 32] = [#(#topic),*];
            #[allow(clippy::too_many_arguments)]
            pub fn #emitter(ctx: &mut ::qwill_sdk::Context<'_>, #(#params),*) -> ::qwill_sdk::Result<()> {
                let mut out = ::qwill_sdk::Writer::new();
                #(#writes)*
                ctx.log(&[Self::#constant], &out.finish())
            }
        }
    });

    let event_items: Vec<Tokens> = event_items.collect();
    let events: Vec<Event> = options.events.into_iter().map(|(_, e)| e).collect();
    let abi = manifest(&name, &methods, &events);
    let abi_bytes = abi.as_bytes();
    let abi_len = abi_bytes.len();
    let abi_lit = LitStr::new(&abi, Span::call_site());
    let byte_lit = syn::LitByteStr::new(abi_bytes, Span::call_site());

    let export = if options.export {
        quote! {
            #[cfg(all(target_arch = "riscv64", target_os = "none"))]
            #[link_section = ".qwill_abi"]
            #[used]
            static __QWILL_ABI: [u8; #abi_len] = *#byte_lit;

            #[cfg(all(target_arch = "riscv64", target_os = "none"))]
            #[no_mangle]
            pub extern "C" fn call() -> i32 {
                // Touch the manifest so the linker keeps its section.
                // SAFETY: reads one byte of a static.
                unsafe { ::core::ptr::read_volatile(&__QWILL_ABI[0]) };
                ::qwill_sdk::run(<#self_ty>::dispatch)
            }
        }
    } else {
        quote!()
    };

    Ok(quote! {
        #block

        impl #self_ty {
            /// This contract's ABI manifest (JSON), also in the program's
            /// `.qwill_abi` section.
            pub const ABI: &'static str = #abi_lit;

            #(#event_items)*

            /// The contract's entry point: decodes the call, runs the method,
            /// encodes its result.
            pub fn dispatch(
                ctx: &mut ::qwill_sdk::Context<'_>,
                input: &[u8],
            ) -> ::qwill_sdk::Result<::qwill_sdk::__private::Vec<u8>> {
                let mut args = ::qwill_sdk::Reader::new(input);
                match args.byte()? {
                    #(#arms)*
                    _ => Err(::qwill_sdk::Error::BadInput),
                }
            }
        }

        #export
    })
}

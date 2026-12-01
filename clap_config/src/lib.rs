use heck::ToKebabCase;
use heck::ToSnakeCase;
// use clap::clap_derive::ClapAttr;
use proc_macro2::TokenStream;
use quote::format_ident;
use quote::quote;
use quote::quote_spanned;
use syn::AngleBracketedGenericArguments;
use syn::Data;
use syn::DeriveInput;
use syn::Expr;
use syn::ExprPath;
use syn::Field;
use syn::Fields;
use syn::GenericArgument;
use syn::Ident;
use syn::Meta;
use syn::PathArguments;
use syn::PathSegment;
use syn::Token;
use syn::Type;
use syn::TypePath;
use syn::TypeTuple;
use syn::Variant;
use syn::parse_macro_input;
use syn::punctuated::Punctuated;
use syn::spanned::Spanned;
use syn::token::Comma;

const CLAP_CONFIG_ATTR_NAME: &str = "clap_config";

/**
Generate a config struct and a method to merge the two values together.

```no_run
# use clap::CommandFactory;
# use clap::Parser;
# use clap_config::ClapConfig;
# use std::fs;

#[derive(ClapConfig, Parser, Debug)]
pub struct Opts {
    #[clap(long)]
    flag: String,
}

// You can use any file format that implements Deserialize.
let config_str = fs::read_to_string("/path/to/config.yaml").unwrap();

// Build an ArgMatches so we can see where each value comes from.
let matches = <Opts as CommandFactory>::command().get_matches();
// Build an instance of the auto-generated <YourStruct>Config struct
let config: OptsConfig = serde_yaml::from_str(&config_str).unwrap();

// Merge the two together into your actual struct.
let opts = Opts::from_merged(matches, Some(config));
```
*/
#[proc_macro_derive(ClapConfig, attributes(clap_config))]
pub fn derive(input: proc_macro::TokenStream) -> proc_macro::TokenStream {
    let input = parse_macro_input!(input as DeriveInput);

    // Name of the struct we're creating a Config version of.
    let input_ident = input.ident;
    // Name of the config struct we' creating.
    let config_ident = &get_config_ident(&input_ident);

    let config_fields;
    let merge_method;
    let config_merge_method;

    let data = &input.data;
    match *data {
        Data::Struct(ref data) => match data.fields {
            Fields::Named(ref fields) => {
                let input_fields = &fields.named;
                // Validate up front, as errors emitted inside the generated struct body are
                // reported as unparsable tokens rather than the actual error.
                let errors = input_fields
                    .iter()
                    .filter_map(|f| is_flatten_field(f).err())
                    .map(|e| e.into_compile_error())
                    .collect::<Vec<_>>();
                if !errors.is_empty() {
                    return proc_macro::TokenStream::from(quote!(#(#errors)*));
                }
                config_fields = make_fields_optional(input_fields);
                merge_method = struct_merge_method(config_ident, input_fields);
                config_merge_method = struct_config_merge_method(input_fields);
            }
            _ => unimplemented!("Unimplemented struct field"),
        },
        Data::Enum(ref data) => {
            let variants = &data.variants;
            config_fields = variants_to_fields(variants);
            merge_method = enum_merge_method(config_ident, variants);
            config_merge_method = enum_config_merge_method(variants);
        }
        _ => unimplemented!("Unimplemented input type"),
    }

    let output = quote!(
        // We currently default everything to pub by default, so don't warn about it.
        #[allow(private_interfaces)]
        #[derive(
            std::default::Default,
            std::fmt::Debug,
            std::clone::Clone,
            serde::Deserialize,
            serde::Serialize,
        )]
        pub struct #config_ident {
            #config_fields
        }

        impl #input_ident {
            #merge_method
        }

        impl #config_ident {
            #config_merge_method
        }
    );
    proc_macro::TokenStream::from(output)
}

fn variants_to_fields(variants: &Punctuated<syn::Variant, Comma>) -> TokenStream {
    let optional_fields = variants.iter().filter_map(|v| {
        let name = Ident::new(
            &v.ident.to_string().as_str().to_snake_case(),
            v.ident.span(),
        );
        // Skip unit subcommand fields (as they have no opts to configure).
        let f = get_variant_field(v)?;
        let ty = make_subcommand_ty(&f.ty);
        Some(quote_spanned!(f.span()=> pub #name: std::option::Option<#ty>))
    });

    quote! {
        #(
            #[serde(skip_serializing_if = "Option::is_none")]
            #optional_fields
        ),*
    }
}

/**
Get the field to use for a variant of a subcommand if there is an associated fieeld.

e.g. for `SubCommand::SubCommandA(opts: Opts)` -> `Some(opts: Opts)`
e.g. for `SubCommand::SubCommandA(Opts)` -> `Some(Opts)`
e.g. for `SubCommand::SubCommandA` -> `None`
*/
fn get_variant_field(v: &Variant) -> Option<&Field> {
    match v.fields {
        Fields::Named(ref fields) => Some(
            fields
                .named
                .iter()
                .next()
                .expect("Expected enum variant to have a single named field"),
        ),
        Fields::Unnamed(ref fields) => Some(
            fields
                .unnamed
                .iter()
                .next()
                .expect("Expected enum variant to have a single unnamed field"),
        ),
        Fields::Unit => None,
    }
}

/// Convert any fields that aren't already `Option<...>` to `Option<...>` fields, ensuring
/// everything is optional.
fn make_fields_optional(fields: &Punctuated<Field, Comma>) -> TokenStream {
    let mut optional_fields = vec![];

    for f in fields {
        let name = &f.ident;
        let f_ty = &f.ty;
        let mut ty = quote!(#f_ty);

        match is_field_marked_skipped(f) {
            Ok(true) => continue,
            Ok(false) => (),
            Err(e) => return quote!(#e),
        }

        let is_config_only = match clap_skip_default(f) {
            Ok(skip) => skip.is_some(),
            Err(e) => return e.into_compile_error(),
        };

        if !is_config_only && is_vec_tuple_string(f) {
            ty = quote!(
                std::collections::BTreeMap<std::string::String, std::string::String>
            );
        }

        let is_flatten = match is_flatten_field(f) {
            Ok(b) => b,
            Err(e) => return e.into_compile_error(),
        };

        if is_flatten {
            // Flattened args are flattened in the config too, so the config mirrors the CLI.
            let ty = match make_config_ty(&f.ty) {
                Ok(ty) => ty,
                Err(e) => return e.into_compile_error(),
            };
            optional_fields.push(quote_spanned!(f.span()=>
                #[serde(flatten)]
                pub #name: #ty
            ))
        } else if is_subcommand_field(f).expect("Failed to check if subcommand field is field") {
            let ty = match make_config_ty(strip_optional_wrapper_if_present(f).unwrap_or(&f.ty)) {
                Ok(ty) => ty,
                Err(e) => return e.into_compile_error(),
            };
            optional_fields.push(quote_spanned!(f.span()=>
                #[serde(flatten, skip_serializing_if = "Option::is_none")]
                pub #name: std::option::Option<#ty>
            ))
        } else if strip_optional_wrapper_if_present(f).is_some() {
            optional_fields.push(quote_spanned!(f.span()=>
                #[serde(skip_serializing_if = "Option::is_none")]
                pub #name: #ty
            ))
        } else {
            optional_fields.push(quote_spanned!(f.span()=>
                #[serde(skip_serializing_if = "Option::is_none")]
                pub #name: std::option::Option<#ty>
            ))
        }
    }

    quote! {
        #(#optional_fields),*
    }
}

fn make_subcommand_ty(ty: &Type) -> Type {
    make_config_ty(ty).unwrap_or_else(|e| panic!("{e}"))
}

/**
Get the config type for a nested (subcommand or flattened) type, e.g. `Foo` -> `FooConfig`, or
`crate::opts::Foo` -> `crate::opts::FooConfig`.
*/
fn make_config_ty(ty: &Type) -> Result<Type, syn::Error> {
    if let Type::Path(TypePath {
        qself: None, path, ..
    }) = ty
        && let Some(last) = path.segments.last()
        && last.arguments.is_none()
    {
        let mut path = path.clone();
        let last = path
            .segments
            .last_mut()
            .expect("Checked that the path has a last segment.");
        last.ident = get_config_ident(&last.ident);
        return Ok(Type::Path(TypePath {
            attrs: Vec::new(),
            qself: None,
            path,
        }));
    }
    Err(syn::Error::new_spanned(
        ty,
        "clap_config: expected a nested (subcommand or flattened) type to be a plain type path \
         without generics, e.g. `Foo` or `crate::opts::Foo`.",
    ))
}

fn get_config_ident(ident: &Ident) -> Ident {
    format_ident!("{ident}Config")
}

/**
Generate method that merges our config into the clap-generated struct, with precedence being:

- Things specified via `--arg` or `$ENV_VAR`
- Things in the config
- Clap defaults
*/
fn struct_merge_method(config_ident: &Ident, fields: &Punctuated<Field, Comma>) -> TokenStream {
    let struct_fields = fields.iter().map(|f| {
        let name = &f.ident;
        quote!(#name)
    });

    let field_updates = fields.iter().map(|f| {
        let name = &f.ident;
        let ty = &f.ty;
        let span = ty.span();
        let name_str = name.as_ref().map(|name| name.to_string()).expect("Expected field to have a name");
        let name_str = name_str.strip_prefix("r#").unwrap_or(&name_str);

        let is_skipped = match is_field_marked_skipped(f) {
            Ok(b) => b,
            Err(e) => return quote!(#e),
        };

        let config_value_expr = if is_skipped {
            quote!(None)
        } else {
            quote!(__clap_config.as_mut().and_then(|c| c.#name.take()))
        };

        let clap_skip = match clap_skip_default(f) {
            Ok(skip) => skip,
            Err(e) => return e.into_compile_error(),
        };

        if let Some(skip_default) = clap_skip {
            // Field isn't a clap arg (`#[clap(skip)]`), so it can only be set in the config.
            let default_expr = skip_default
                .map_or_else(|| quote!(::std::default::Default::default()), |e| quote!(#e));
            if strip_optional_wrapper_if_present(f).is_some() {
                quote_spanned! {span=>
                    let #name: #ty = {
                        let config_value: #ty = #config_value_expr;
                        if config_value.is_some() {
                            config_value
                        } else {
                            #default_expr
                        }
                    };
                }
            } else {
                quote_spanned! {span=>
                    let #name: #ty = {
                        let config_value: std::option::Option<#ty> = #config_value_expr;
                        config_value.unwrap_or_else(|| #default_expr)
                    };
                }
            }
        } else if match is_flatten_field(f) {
            Ok(b) => b,
            Err(e) => return e.into_compile_error(),
        } {
            // Flattened args share our `ArgMatches`, so pass them through to be consumed.
            quote_spanned! {span=>
                let #name: #ty = <#ty>::__clap_config_from_merged_matches(
                    __clap_matches,
                    __clap_config.as_mut().map(|c| ::std::mem::take(&mut c.#name)),
                );
            }
        } else if is_subcommand_field(f).expect("Failed to check if field is subcommand.") {
            if let Some(stripped_ty) = strip_optional_wrapper_if_present(f) {
                quote_spanned! {span=>
                    let #name: #ty = {
                        if let Some((subcommand_name,
                                     subcommand_matches)) = __clap_matches.remove_subcommand() {
                            Some(#stripped_ty :: from_merged(
                                subcommand_name,
                                subcommand_matches,
                                __clap_config.as_ref().and_then(|c| c.#name.clone())
                            ))
                        } else {
                            None
                        }
                    };
                }
            } else {
                quote_spanned! {span=>
                    let (subcommand_name, subcommand_matches) = __clap_matches.remove_subcommand().expect("Subcommand is required, so expected it to be set.");
                    let #name: #ty = #ty :: from_merged(
                        subcommand_name,
                        subcommand_matches,
                        __clap_config.as_ref().and_then(|c| c.#name.clone())
                    );
                }
            }
        } else if let Some(stripped_ty) = strip_optional_wrapper_if_present(f) {
            // User-specified field's type was `Option<T>`
            quote_spanned! {span=>
                let #name: #ty = {
                    let config_value: #ty = #config_value_expr;
                    if __clap_matches.contains_id(#name_str) {
                        let value_source = __clap_matches.value_source(#name_str).expect("checked contains_id");
                        let matches_value: #stripped_ty = __clap_matches.remove_one(#name_str).expect("checked contains_id");
                        if value_source == clap::parser::ValueSource::DefaultValue {
                            Some(config_value.unwrap_or(matches_value))
                        } else {
                            Some(matches_value)
                        }
                    } else {
                        config_value
                    }
                };
            }
        } else if is_vec_tuple_string(f) {
            quote_spanned! {span=>
                let #name: #ty = {
                    let config_value: std::option::Option<std::collections::BTreeMap<std::string::String, std::string::String>> = #config_value_expr;
                    if __clap_matches.contains_id(#name_str) {
                        let value_source = __clap_matches.value_source(#name_str).expect("checked contains_id");
                        let matches_value: #ty = __clap_matches.remove_many(#name_str).expect("checked contains_id").collect();
                        if value_source == clap::parser::ValueSource::DefaultValue {
                            config_value
                                .map_or(matches_value, |m| m
                                    .into_iter()
                                    .collect::<Vec<(std::string::String, std::string::String)>>()
                                )
                        } else {
                            matches_value
                        }
                    } else {
                        config_value
                            .map_or_default(|h|
                                h.into_iter()
                                 .collect::<Vec<(std::string::String, std::string::String)>>()
                            )
                    }
                };
            }
        } else if strip_vec_wrapper_if_present(f).is_some() {
            // User-specified field's type was `Vec<T>`
            quote_spanned! {span=>
                let #name: #ty = {
                    let config_value: std::option::Option<#ty> = #config_value_expr;
                    if __clap_matches.contains_id(#name_str) {
                        let value_source = __clap_matches.value_source(#name_str).expect("checked contains_id");
                        let matches_value: #ty = __clap_matches.remove_many(#name_str).expect("checked contains_id").collect();
                        if value_source == clap::parser::ValueSource::DefaultValue {
                            config_value.unwrap_or(matches_value)
                        } else {
                            matches_value
                        }
                    } else {
                        config_value.unwrap_or_default()
                    }
                };
            }
        } else {
            quote_spanned! {span=>
                let #name: #ty = {
                    let config_value: std::option::Option<#ty> = #config_value_expr;
                    if __clap_matches.contains_id(#name_str) {
                        let value_source = __clap_matches.value_source(#name_str).expect("checked contains_id");
                        let matches_value: #ty = __clap_matches.remove_one(#name_str).expect("checked contains_id");
                        if value_source == clap::parser::ValueSource::DefaultValue {
                            config_value.unwrap_or(matches_value)
                        } else {
                            matches_value
                        }
                    } else {
                        config_value.expect(&format!("Required arg '{}' not provided in args or config.", #name_str))
                    }
                };
            }
        }
    });

    quote! {
        pub fn from_merged(
            mut __clap_matches: clap::ArgMatches,
            __clap_config: ::std::option::Option<#config_ident>
        ) -> Self {
            Self::__clap_config_from_merged_matches(&mut __clap_matches, __clap_config)
        }

        /// Implementation of `from_merged()` that consumes values from borrowed matches, so that
        /// `#[clap(flatten)]`ed structs can share their parent's `ArgMatches`.
        #[doc(hidden)]
        pub fn __clap_config_from_merged_matches(
            __clap_matches: &mut clap::ArgMatches,
            mut __clap_config: ::std::option::Option<#config_ident>
        ) -> Self {

            #(#field_updates)*

            Self {
                #(#struct_fields),*
            }
        }
    }
}

/**
Generate subcommand merging method that merges our config into the clap-generated enum, with precedence being:

- Things specified via `--arg` or `$ENV_VAR`
- Things in the config
- Clap defaults
*/
fn enum_merge_method(config_ident: &Ident, variants: &Punctuated<Variant, Comma>) -> TokenStream {
    let match_arms = variants.iter().map(|v| {
        let name = &v.ident;
        // TODO(gib): handle non-standard formats.
        let kebab_case_name = &name.to_string().as_str().to_kebab_case();
        let snake_case_ident = Ident::new(&name.to_string().as_str().to_snake_case(), name.span());
        let Some(f) = get_variant_field(v) else {
            // Unit variant has no fields, so just return it.
            return quote!(#kebab_case_name => Self::#name,);
        };
        let ty = &f.ty;

        let subcmd_opts_name = &ty;

        quote! {
            #kebab_case_name => Self::#name(
                #subcmd_opts_name::from_merged(__clap_matches,
                    __clap_config.and_then(|c| c.#snake_case_ident))
            ),
        }
    });

    quote! {
        pub fn from_merged(
            subcommand_name: String,
            mut __clap_matches: clap::ArgMatches,
            mut __clap_config: ::std::option::Option<#config_ident>
        ) -> Self {
            match subcommand_name.as_str() {
                #(#match_arms)*
                _ => unimplemented!("Should have exhaustively checked all possible subcommands."),
            }
        }
    }
}

/// Generate a method on the config struct that merges two configs field by field.
fn struct_config_merge_method(fields: &Punctuated<Field, Comma>) -> TokenStream {
    let field_merges = fields.iter().filter_map(|f| {
        let name = &f.ident;
        match is_field_marked_skipped(f) {
            Ok(true) => return None,
            Ok(false) => (),
            Err(e) => return Some(e),
        }
        let is_subcommand = match is_subcommand_field(f) {
            Ok(b) => b,
            Err(e) => return Some(e.into_compile_error()),
        };
        let is_flatten = match is_flatten_field(f) {
            Ok(b) => b,
            Err(e) => return Some(e.into_compile_error()),
        };
        Some(if is_flatten {
            quote_spanned!(f.span()=> #name: self.#name.merge(fallback.#name),)
        } else if is_subcommand {
            nested_config_merge(f.span(), name)
        } else {
            quote_spanned!(f.span()=> #name: self.#name.or(fallback.#name),)
        })
    });

    config_merge_method_tokens(quote!(Self { #(#field_merges)* }))
}

/// Generate a method on the subcommand config struct that merges two configs variant by variant.
fn enum_config_merge_method(variants: &Punctuated<Variant, Comma>) -> TokenStream {
    let variant_merges = variants.iter().filter_map(|v| {
        get_variant_field(v)?;
        let name = Ident::new(
            &v.ident.to_string().as_str().to_snake_case(),
            v.ident.span(),
        );
        Some(nested_config_merge(v.span(), &Some(name)))
    });

    config_merge_method_tokens(quote!(Self { #(#variant_merges)* }))
}

/// Wrap the struct expression built by the merge method generators in the `merge` method.
fn config_merge_method_tokens(merged: TokenStream) -> TokenStream {
    quote! {
        /**
        Merge two configs, preferring values set in `self` and falling back to values set in
        `fallback`.

        Subcommand configs are merged recursively. All other values (including `Vec`s and maps) are
        taken from `self` if set, otherwise from `fallback`, they are not combined.

        This is useful for layering configs, e.g. a more specific config over a general one, before
        passing the result to `from_merged()`.
        */
        #[must_use]
        pub fn merge(self, fallback: Self) -> Self {
            #merged
        }
    }
}

/// Generate a field initializer that recursively merges an optional nested (subcommand) config.
fn nested_config_merge(span: proc_macro2::Span, name: &Option<Ident>) -> TokenStream {
    quote_spanned! {span=>
        #name: match (self.#name, fallback.#name) {
            (Some(preferred), Some(fallback)) => Some(preferred.merge(fallback)),
            (preferred, fallback) => preferred.or(fallback),
        },
    }
}

/**
Returns `Ok(Some(default))` if the field has a `#[clap(skip)]` or `#[arg(skip)]` attribute (where
`default` is the expression passed as `skip = <expr>`, if any), else `Ok(None)`.

These fields aren't clap args, so can only be set in the config file.
*/
fn clap_skip_default(f: &Field) -> Result<Option<Option<Expr>>, syn::Error> {
    for attr in f.attrs.iter() {
        if attr.path().is_ident("clap") || attr.path().is_ident("arg") {
            for meta in attr.parse_args_with(Punctuated::<Meta, Token![,]>::parse_terminated)? {
                match meta {
                    Meta::Path(path) if path.is_ident("skip") => return Ok(Some(None)),
                    Meta::NameValue(name_value) if name_value.path.is_ident("skip") => {
                        return Ok(Some(Some(name_value.value)));
                    }
                    _ => (),
                }
            }
        }
    }
    Ok(None)
}

// TODO(gib): steal from
// <https://stackoverflow.com/questions/55271857/how-can-i-get-the-t-from-an-optiont-when-using-syn>
// ?
/// If the field type is `Option<Foo>`, return `Some(Foo)`. Else return `None`.
fn strip_optional_wrapper_if_present(f: &Field) -> Option<&Type> {
    let ty = &f.ty;
    if let Type::Path(TypePath { path, .. }) = ty
        && let Some(PathSegment { ident, arguments }) = path.segments.last()
        && ident == &Ident::new("Option", f.span())
        && let PathArguments::AngleBracketed(AngleBracketedGenericArguments { args, .. }) =
            arguments
        && let Some(GenericArgument::Type(inner_type)) = args.first()
    {
        return Some(inner_type);
    }
    None
}

/// If the field type is `Vec<(String, String)>`, return `true`. Else return `false`.
fn is_vec_tuple_string(f: &Field) -> bool {
    let ty = &f.ty;
    fn path_is_ident(elem: Option<&Type>, ident: &Ident) -> bool {
        let Some(elem) = elem else { return false };
        if let Type::Path(TypePath { path, .. }) = elem {
            return path.is_ident(ident);
        }
        false
    }

    if let Type::Path(TypePath { path, .. }) = ty
        && let Some(PathSegment { ident, arguments }) = path.segments.last()
        && ident == &Ident::new("Vec", f.span())
        && let PathArguments::AngleBracketed(AngleBracketedGenericArguments { args, .. }) =
            arguments
        && let Some(GenericArgument::Type(Type::Tuple(TypeTuple { elems, .. }))) = args.first()
    {
        let string_ident = Ident::new("String", f.span());
        if path_is_ident(elems.first(), &string_ident) && path_is_ident(elems.last(), &string_ident)
        {
            return true;
        }
    }
    false
}

/// If the field type is `Vec<Foo>`, return `Some(Foo)`. Else return `None`.
fn strip_vec_wrapper_if_present(f: &Field) -> Option<&Type> {
    let ty = &f.ty;

    if let Type::Path(TypePath { path, .. }) = ty
        && let Some(PathSegment { ident, arguments }) = path.segments.last()
        && ident == &Ident::new("Vec", f.span())
        && let PathArguments::AngleBracketed(AngleBracketedGenericArguments { args, .. }) =
            arguments
        && let Some(GenericArgument::Type(inner_type)) = args.first()
    {
        return Some(inner_type);
    }

    None
}

// Returns whether the field has a field attribute `#[clap(subcommand)]`.
fn is_subcommand_field(f: &Field) -> Result<bool, syn::Error> {
    let mut is_subcommand = false;
    'outer: for attr in f.attrs.iter() {
        if attr.path().is_ident("clap") {
            for meta in attr.parse_args_with(Punctuated::<Meta, Token![,]>::parse_terminated)? {
                if let Meta::Path(path) = meta
                    && path.is_ident(&Ident::new("subcommand", path.span()))
                {
                    is_subcommand = true;
                    break 'outer;
                }
            }
        }
    }

    Ok(is_subcommand)
}

/**
Returns whether the field has a `#[clap(flatten)]` or `#[command(flatten)]` attribute.

Errors for `Option<T>` flattened fields, which aren't supported yet.
*/
fn is_flatten_field(f: &Field) -> Result<bool, syn::Error> {
    for attr in f.attrs.iter() {
        if attr.path().is_ident("clap") || attr.path().is_ident("command") {
            for meta in attr.parse_args_with(Punctuated::<Meta, Token![,]>::parse_terminated)? {
                if let Meta::Path(path) = meta
                    && path.is_ident("flatten")
                {
                    if strip_optional_wrapper_if_present(f).is_some() {
                        return Err(syn::Error::new_spanned(
                            &f.ty,
                            "clap_config doesn't support `Option<T>` flattened fields yet.",
                        ));
                    }
                    return Ok(true);
                }
            }
        }
    }
    Ok(false)
}

/// Check whether the user has asked us to skip generating/checking the config for this field.
fn is_field_marked_skipped(f: &Field) -> Result<bool, TokenStream> {
    for attr in f.attrs.iter() {
        if attr.path().is_ident(CLAP_CONFIG_ATTR_NAME) {
            let expr = attr
                .parse_args::<Expr>()
                .map_err(|e| e.into_compile_error())?;
            if let Expr::Path(ExprPath { path, .. }) = expr {
                if path.is_ident("skip") {
                    return Ok(true);
                } else {
                    return Err(syn::Error::new_spanned(
                        &attr.meta,
                        format!("expected `clap_config(skip)`, found {}", quote!(#attr)),
                    )
                    .into_compile_error());
                }
            }
        }
    }

    Ok(false)
}

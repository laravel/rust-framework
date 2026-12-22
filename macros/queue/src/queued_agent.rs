use proc_macro2::TokenStream;
use quote::quote;
use syn::parse::{Parse, ParseStream};
use syn::{Path, Token};

use crate::job;

/// The agent and the job options that `#[ai::agent(queued(..))]` passes on.
pub(crate) struct QueuedAgent {
    agent: Path,
    options: job::Options,
}

impl Parse for QueuedAgent {
    fn parse(input: ParseStream) -> syn::Result<Self> {
        let agent = input.parse()?;
        input.parse::<Token![,]>()?;

        Ok(Self {
            agent,
            options: input.parse()?,
        })
    }
}

pub(crate) fn expand(QueuedAgent { agent, options }: QueuedAgent) -> syn::Result<TokenStream> {
    if options.unique || options.debounce_for {
        return Err(syn::Error::new_spanned(
            &agent,
            "an agent's queued prompts can't be unique or debounced: dispatch a job that prompts the agent instead",
        ));
    }
    let name = &agent.segments.last().expect("a path has a segment").ident;
    let items = options.items(name);

    Ok(quote! {
        impl ::laravel::ai::QueuedAgent for #agent {
            #items
        }

        ::laravel::__inventory::submit! {
            ::laravel::queue::__Registration::new::<::laravel::ai::QueuedPrompt<#agent>>()
        }
    })
}

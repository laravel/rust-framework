//! The input a handler accepts, before any client-specific defaults or formatting.

use std::any::TypeId;
use std::collections::HashMap;

use super::pattern::Segment;
use super::{ChannelInfo, Params, RouteInfo};
use crate::wayfinder::{__Argument, __Role, Describe, Type, Types};

#[derive(Default)]
pub(super) struct Signature {
    pub parameters: Vec<Parameter>,
    pub query: Option<Type>,
    pub input: Option<Type>,
}

pub(super) struct Parameter {
    pub name: String,
    pub optional: bool,
    pub ty: Type,
    pub model_key: Option<&'static str>,
}

pub(super) struct Extractors(HashMap<TypeId, &'static __Argument>);

impl Extractors {
    pub fn registered() -> Self {
        let mut extractors = HashMap::new();
        for argument in inventory::iter::<__Argument> {
            for &id in (argument.extractors)() {
                extractors.insert(id, argument);
            }
        }
        Self(extractors)
    }

    pub fn route(&self, route: &RouteInfo, types: &mut Types) -> Signature {
        let domain = route.domain.iter().flat_map(|host| labels(host));
        let path = route.uri.split('/').filter_map(|segment| {
            let param = Segment::parse(segment).placeholder?;
            Some((param.name, param.field, param.optional))
        });
        self.describe(&route.extractors, domain.chain(path), types)
    }

    pub fn channel(&self, channel: &ChannelInfo, types: &mut Types) -> Vec<Parameter> {
        self.describe(&channel.extractors, labels(&channel.pattern), types)
            .parameters
    }

    fn describe<'a>(
        &self,
        ids: &[TypeId],
        names: impl Iterator<Item = (&'a str, Option<&'a str>, bool)>,
        types: &mut Types,
    ) -> Signature {
        let mut signature = Signature::default();
        let mut bindings = Vec::new();
        let mut params = Vec::new();
        for argument in ids.iter().filter_map(|id| self.0.get(id)) {
            match (argument.describe)(types) {
                __Role::Query(ty) => signature.query = Some(ty),
                __Role::Input(ty) => signature.input = Some(ty),
                __Role::Binding { parameter, key, model } => bindings.push((parameter, key, model)),
                __Role::Params(ty) => params.push(ty),
            }
        }

        for (name, field, optional) in names {
            let (ty, model_key) =
                if let Some((_, key, model)) = bindings.iter().find(|(parameter, ..)| *parameter == name) {
                    let rust = field.unwrap_or(key);
                    types
                        .fields(model)
                        .and_then(|fields| fields.iter().find(|f| f.rust == rust))
                        .map_or((&Type::Unknown, None), |field| (&field.ty, Some(field.name)))
                } else {
                    let ty = params.iter().find_map(|ty| match types.fields(ty) {
                        Some(fields) => fields.iter().find(|f| f.name == name).map(|f| &f.ty),
                        None => Some(ty),
                    });
                    (ty.unwrap_or(&Type::Unknown), None)
                };
            let ty = match ty {
                Type::Nullable(inner) => inner.as_ref(),
                ty => ty,
            };
            signature.parameters.push(Parameter {
                name: name.to_owned(),
                optional,
                ty: ty.clone(),
                model_key,
            });
        }
        signature
    }
}

fn labels(pattern: &str) -> impl Iterator<Item = (&str, Option<&str>, bool)> {
    pattern
        .split('.')
        .filter_map(|part| Some((part.strip_prefix('{')?.strip_suffix('}')?, None, false)))
}

macro_rules! scalar_params {
    ($($ty:ty),*) => {$(
        inventory::submit! {
            __Argument {
                extractors: || const { &[TypeId::of::<Params<$ty>>(), TypeId::of::<Params<Option<$ty>>>()] },
                describe: |types| __Role::Params(<$ty>::describe(types)),
            }
        }
    )*};
}

scalar_params!(
    String, char, bool, i8, i16, i32, i64, i128, isize, u8, u16, u32, u64, u128, usize, f32, f64
);

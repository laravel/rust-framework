use std::borrow::Cow;

/// A primitive parameter, retaining its encoding type even when it is SQL NULL.
/// References and optional primitives convert automatically; collections other than bytes,
/// dates and custom codecs remain available through typed connections.
///
/// ```
/// use laravel::db::Value;
/// let text: Value = "hello".into();
/// let null: Value = None::<i64>.into();
/// ```
#[derive(Clone, Debug)]
pub enum Value<'a> {
    /// Boolean or SQL NULL.
    Boolean(Option<bool>),
    /// Signed 16-bit integer or SQL NULL.
    SmallInteger(Option<i16>),
    /// Signed 32-bit integer or SQL NULL.
    Integer(Option<i32>),
    /// Signed 64-bit integer or SQL NULL.
    BigInteger(Option<i64>),
    /// 32-bit floating-point value or SQL NULL.
    Real(Option<f32>),
    /// 64-bit floating-point value or SQL NULL.
    Double(Option<f64>),
    /// Unicode text or SQL NULL.
    Text(Option<Cow<'a, str>>),
    /// Binary bytes or SQL NULL.
    Binary(Option<Cow<'a, [u8]>>),
}

macro_rules! primitive {
    ($type:ty, $variant:ident) => {
        impl Nullable for $type {
            fn null() -> Value<'static> {
                Value::$variant(None)
            }
        }
        impl From<$type> for Value<'_> {
            fn from(value: $type) -> Self {
                Self::$variant(Some(value))
            }
        }
        impl From<&$type> for Value<'_> {
            fn from(value: &$type) -> Self {
                Self::$variant(Some(*value))
            }
        }
    };
}

primitive!(bool, Boolean);
primitive!(i16, SmallInteger);
primitive!(i32, Integer);
primitive!(i64, BigInteger);
primitive!(f32, Real);
primitive!(f64, Double);

impl From<i8> for Value<'_> {
    fn from(value: i8) -> Self {
        Self::SmallInteger(Some(value.into()))
    }
}

impl From<&i8> for Value<'_> {
    fn from(value: &i8) -> Self {
        Self::SmallInteger(Some((*value).into()))
    }
}

impl Nullable for i8 {
    fn null() -> Value<'static> {
        Value::SmallInteger(None)
    }
}

impl<'a, T: Nullable + Into<Value<'a>>> From<Option<T>> for Value<'a> {
    fn from(value: Option<T>) -> Self {
        if let Some(value) = value {
            return value.into();
        }

        T::null()
    }
}

impl<'a, T: Nullable> From<&'a Option<T>> for Value<'a>
where
    &'a T: Into<Value<'a>>,
{
    fn from(value: &'a Option<T>) -> Self {
        match value {
            Some(value) => value.into(),
            None => T::null(),
        }
    }
}

trait Nullable {
    fn null() -> Value<'static>;
}

impl<T: Nullable + ?Sized> Nullable for &T {
    fn null() -> Value<'static> {
        T::null()
    }
}

macro_rules! buffer {
    ($owned:ty, $borrowed:ty, $variant:ident) => {
        impl Nullable for $owned {
            fn null() -> Value<'static> {
                Value::$variant(None)
            }
        }
        impl Nullable for $borrowed {
            fn null() -> Value<'static> {
                Value::$variant(None)
            }
        }
        impl From<$owned> for Value<'_> {
            fn from(value: $owned) -> Self {
                Self::$variant(Some(Cow::Owned(value)))
            }
        }
        impl<'a> From<&'a $borrowed> for Value<'a> {
            fn from(value: &'a $borrowed) -> Self {
                Self::$variant(Some(Cow::Borrowed(value)))
            }
        }
        impl<'a> From<&'a $owned> for Value<'a> {
            fn from(value: &'a $owned) -> Self {
                Self::$variant(Some(Cow::Borrowed(value)))
            }
        }
        impl<'a> From<&&'a $borrowed> for Value<'a> {
            fn from(value: &&'a $borrowed) -> Self {
                Self::$variant(Some(Cow::Borrowed(*value)))
            }
        }
        impl<'a> From<&&'a $owned> for Value<'a> {
            fn from(value: &&'a $owned) -> Self {
                Self::$variant(Some(Cow::Borrowed(*value)))
            }
        }
    };
}

buffer!(String, str, Text);
buffer!(Vec<u8>, [u8], Binary);

impl<const N: usize> Nullable for [u8; N] {
    fn null() -> Value<'static> {
        Value::Binary(None)
    }
}

impl<'a, const N: usize> From<&'a [u8; N]> for Value<'a> {
    fn from(value: &'a [u8; N]) -> Self {
        Self::Binary(Some(Cow::Borrowed(value)))
    }
}

impl<'a> From<&Value<'a>> for Value<'a> {
    fn from(value: &Value<'a>) -> Self {
        value.clone()
    }
}

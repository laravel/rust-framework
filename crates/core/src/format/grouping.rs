use icu_decimal::provider::{DecimalDigitsV1, DecimalSymbolsV1, GroupingSizes};
use icu_experimental::dimension::provider::currency::{
    essentials::CurrencyEssentialsV1,
    fractions::CurrencyFractionsV1,
    no_currency::CurrencyPatternsNoCurrencyV1,
    symbols::{CurrencyDecimalSymbolsV1, CurrencySymbolsV1},
};
use icu_experimental::dimension::provider::percent::DecimalPercentV1;
use icu_provider::prelude::*;

/// Controls grouping in number, currency, and percentage presentation.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum GroupingStrategy {
    /// Follow the locale's preferred minimum grouping digits.
    #[default]
    Auto,
    /// Group as soon as the primary group size permits it.
    Always,
    /// Omit grouping separators.
    Never,
    /// Require at least two digits before the first group, or the locale's larger minimum.
    Min2,
}

impl GroupingStrategy {
    fn apply(self, sizes: &mut GroupingSizes) {
        match self {
            Self::Auto => {}
            Self::Always => sizes.min_grouping = 1,
            Self::Never => sizes.primary = 0,
            Self::Min2 => sizes.min_grouping = sizes.min_grouping.max(2),
        }
    }
}

// ICU4X's decimal Always currently behaves like Auto. Adjust only presentation metadata,
// including currency overrides, rather than editing the formatted text or parser symbols.
pub(super) struct GroupingProvider(pub GroupingStrategy);

macro_rules! symbols {
    ($marker:ty, $provider:expr) => {
        impl DataProvider<$marker> for GroupingProvider {
            fn load(&self, req: DataRequest<'_>) -> Result<DataResponse<$marker>, DataError> {
                let mut response: DataResponse<$marker> = $provider.load(req)?;
                let strategy = self.0;
                if strategy != GroupingStrategy::Auto {
                    response
                        .payload
                        .with_mut(move |symbols| strategy.apply(&mut symbols.grouping_sizes));
                }
                Ok(response)
            }
        }
    };
}
symbols!(DecimalSymbolsV1, icu_decimal::provider::Baked);
symbols!(CurrencyDecimalSymbolsV1, icu_experimental::provider::Baked);

macro_rules! delegate {
    ($provider:expr, $($marker:ty),+ $(,)?) => {$(
        impl DataProvider<$marker> for GroupingProvider {
            fn load(&self, req: DataRequest<'_>) -> Result<DataResponse<$marker>, DataError> {
                $provider.load(req)
            }
        }
    )+};
}
delegate!(icu_decimal::provider::Baked, DecimalDigitsV1);
delegate!(
    icu_experimental::provider::Baked,
    CurrencyEssentialsV1,
    CurrencySymbolsV1,
    CurrencyPatternsNoCurrencyV1,
    CurrencyFractionsV1,
    DecimalPercentV1,
);

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn currency_overrides_receive_the_same_grouping_policy() {
        let locale = "it".parse().unwrap();
        let req = DataRequest {
            id: DataIdentifierBorrowed::for_marker_attributes_and_locale(
                DataMarkerAttributes::from_str_or_panic("ITL"),
                &locale,
            ),
            ..Default::default()
        };
        let original: DataResponse<CurrencyDecimalSymbolsV1> = icu_experimental::provider::Baked.load(req).unwrap();
        for strategy in [
            GroupingStrategy::Auto,
            GroupingStrategy::Always,
            GroupingStrategy::Never,
            GroupingStrategy::Min2,
        ] {
            let actual: DataResponse<CurrencyDecimalSymbolsV1> = GroupingProvider(strategy).load(req).unwrap();
            let mut expected = original.payload.get().grouping_sizes;
            strategy.apply(&mut expected);
            assert_eq!(actual.payload.get().grouping_sizes, expected);
            assert_eq!(actual.payload.get().strings, original.payload.get().strings);
        }
    }

    #[test]
    fn min2_preserves_larger_minimums_and_always_preserves_group_sizes() {
        let mut sizes = GroupingSizes {
            primary: 3,
            secondary: 2,
            min_grouping: 3,
        };
        GroupingStrategy::Min2.apply(&mut sizes);
        assert_eq!(sizes.min_grouping, 3);
        GroupingStrategy::Always.apply(&mut sizes);
        assert_eq!(
            sizes,
            GroupingSizes {
                primary: 3,
                secondary: 2,
                min_grouping: 1
            }
        );
    }
}

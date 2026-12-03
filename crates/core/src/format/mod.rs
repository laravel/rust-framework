//! Locale-aware presentation of exact decimals and dates.

mod grouping;
mod parsing;

use grouping::GroupingProvider;
pub use grouping::GroupingStrategy;

use std::cell::RefCell;

use icu_decimal::DecimalFormatter;
use icu_decimal::provider::{DecimalDigitsV1, DecimalSymbolsV1};
use icu_experimental::dimension::currency::CurrencyType;
use icu_experimental::dimension::currency::formatter::CurrencyFormatter;
use icu_experimental::dimension::percent::formatter::PercentFormatter;
use icu_locale::Locale;
use icu_provider::prelude::*;

use crate::numeric::Decimal;

/// A localized calendar date's presentation length.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum DateStyle {
    /// A numeric date with the locale's short year convention.
    Short,
    /// The locale's medium date pattern.
    Medium,
    /// A date with a full month name.
    #[default]
    Long,
}

/// An invalid formatting argument, input, or unavailable locale data.
#[derive(Clone, Debug, thiserror::Error)]
#[non_exhaustive]
pub enum FormatError {
    /// The locale is not a valid Unicode locale identifier.
    #[error("invalid locale `{0}`")]
    Locale(String),
    /// Locale data could not be loaded.
    #[error("locale formatting data is unavailable: {0}")]
    Data(String),
    /// The currency is not a three-letter ISO currency code.
    #[error("invalid currency code `{0}`: expected three ASCII letters")]
    Currency(String),
    /// The requested precision exceeds the supported bound.
    #[error("decimal places must be between 0 and 1024")]
    Precision,
    /// The input is not a valid number in the selected locale.
    #[error("invalid localized number")]
    Number,
    /// A decimal exceeds the formatter's input range.
    #[error("decimal is outside the supported formatting range")]
    Range,
    /// A calendar date cannot be represented by the backend.
    #[error("date is outside the supported formatting range")]
    Date,
}

impl From<icu_provider::DataError> for FormatError {
    fn from(error: icu_provider::DataError) -> Self {
        Self::Data(error.to_string())
    }
}

/// A formatter with a captured locale, independent of later changes to the application context.
///
/// ```
/// use laravel::format::Formatter;
/// let formatter = Formatter::new("de")?;
/// let amount = "1234.5".parse()?;
/// assert_eq!(formatter.number(&amount, 2)?, "1.234,50");
/// # Ok::<_, laravel::Error>(())
/// ```
#[derive(Debug)]
pub struct Formatter {
    locale: Locale,
    grouping: GroupingStrategy,
    decimal: DecimalFormatter,
    symbols: DataPayload<DecimalSymbolsV1>,
    digits: DataPayload<DecimalDigitsV1>,
}

impl Formatter {
    /// Captures the current application's locale.
    ///
    /// # Errors
    /// Returns an error for an invalid locale or unavailable data.
    ///
    /// # Panics
    /// Panics outside the application, like [`crate::lang::locale`].
    #[track_caller]
    pub fn current() -> Result<Self, FormatError> {
        Self::new(&crate::lang::locale())
    }

    /// Creates a formatter for an explicit locale, including identifiers such as `pt_BR`.
    /// Translation files are not required. This constructor also works outside an application.
    ///
    /// # Errors
    /// Returns an error for an invalid locale or unavailable data.
    pub fn new(locale: &str) -> Result<Self, FormatError> {
        let locale: Locale = locale
            .replace('_', "-")
            .parse()
            .map_err(|_| FormatError::Locale(locale.to_owned()))?;
        let provider = Capture::default();
        let decimal = DecimalFormatter::try_new_unstable(&provider, (&locale).into(), Default::default())?;
        // A successfully constructed decimal formatter loaded both payloads through Capture.
        let symbols = provider.symbols.into_inner().ok_or(FormatError::Number)?;
        let digits = provider.digits.into_inner().ok_or(FormatError::Number)?;
        Ok(Self {
            locale,
            grouping: GroupingStrategy::Auto,
            decimal,
            symbols,
            digits,
        })
    }

    /// Sets the grouping policy for numbers, currencies, and percentages.
    /// Parsing continues to use the locale's original symbols and grouping sizes.
    ///
    /// ```
    /// use laravel::format::{Formatter, GroupingStrategy};
    /// let formatter = Formatter::new("it")?.with_grouping(GroupingStrategy::Always)?;
    /// assert_eq!(formatter.number(&"1234.50".parse()?, 2)?, "1.234,50");
    /// # Ok::<_, laravel::Error>(())
    /// ```
    ///
    /// # Errors
    /// Returns an error if locale data cannot be loaded.
    pub fn with_grouping(mut self, strategy: GroupingStrategy) -> Result<Self, FormatError> {
        self.decimal =
            DecimalFormatter::try_new_unstable(&GroupingProvider(strategy), (&self.locale).into(), Default::default())?;
        self.grouping = strategy;
        Ok(self)
    }

    /// Formats a number with exactly `decimals` fractional digits, rounding half-even.
    ///
    /// # Errors
    /// Returns an error for precision above 1024 or a value outside the supported range.
    pub fn number(&self, value: &Decimal, decimals: u16) -> Result<String, FormatError> {
        let value = fixed(value, decimals)?;
        Ok(self.decimal.format(&value).to_string())
    }

    /// Formats an amount using the currency's standard fraction precision and locale pattern.
    /// This does not convert between currencies. Rounding is half-even.
    ///
    /// # Errors
    /// Returns an error for malformed currency codes, unavailable data, or unsupported values.
    pub fn currency(&self, value: &Decimal, code: &str) -> Result<String, FormatError> {
        use icu_experimental::dimension::provider::currency::fractions::CurrencyFractionsV1;
        if code.len() != 3 || !code.bytes().all(|b| b.is_ascii_alphabetic()) {
            return Err(FormatError::Currency(code.to_owned()));
        }
        let currency: CurrencyType = code
            .to_ascii_lowercase()
            .parse()
            .map_err(|_| FormatError::Currency(code.to_owned()))?;
        let fractions: DataPayload<CurrencyFractionsV1> =
            icu_experimental::provider::Baked.load(Default::default())?.payload;
        let digits = fractions.get().resolve(currency).digits;
        let value = fixed(value, u16::from(digits))?;
        let formatter = CurrencyFormatter::try_new_symbol_unstable(
            &GroupingProvider(self.grouping),
            (&self.locale).into(),
            currency,
            Default::default(),
        )?;
        Ok(formatter.format_fixed_decimal(&value).to_string())
    }

    /// Formats percent units: `12.5` means twelve and a half percent, without multiplying by 100.
    ///
    /// # Errors
    /// Returns an error for precision above 1024, unavailable data, or unsupported values.
    pub fn percent(&self, value: &Decimal, decimals: u16) -> Result<String, FormatError> {
        let value = fixed(value, decimals)?;
        let formatter = PercentFormatter::try_new_unstable(
            &GroupingProvider(self.grouping),
            (&self.locale).into(),
            Default::default(),
        )?;
        Ok(formatter.format(&value).to_string())
    }

    /// Formats a civil date with a localized pattern. Convert timestamps to their display
    /// timezone before passing their civil date to this method.
    ///
    /// # Errors
    /// Returns an error for unavailable data or an unsupported date.
    pub fn date(&self, value: jiff::civil::Date, style: DateStyle) -> Result<String, FormatError> {
        use icu_datetime::{DateTimeFormatter, fieldsets::YMD};
        let date = icu_calendar::Date::try_new_iso(i32::from(value.year()), value.month() as u8, value.day() as u8)
            .map_err(|_| FormatError::Date)?;
        let fields = match style {
            DateStyle::Short => YMD::short(),
            DateStyle::Medium => YMD::medium(),
            DateStyle::Long => YMD::long(),
        };
        let formatter = DateTimeFormatter::try_new((&self.locale).into(), fields)
            .map_err(|error| FormatError::Data(error.to_string()))?;
        Ok(formatter.format(&date).to_string())
    }
}

fn fixed(value: &Decimal, decimals: u16) -> Result<fixed_decimal::Decimal, FormatError> {
    if decimals > 1024 {
        return Err(FormatError::Precision);
    }
    // Round before rescaling: with_scale by itself truncates.
    let mut value: fixed_decimal::Decimal = value
        .round(i64::from(decimals))
        .with_scale(i64::from(decimals))
        .to_string()
        .parse()
        .map_err(|_| FormatError::Range)?;
    value.pad_end(-(decimals as i16));
    Ok(value)
}

/// Captures the exact symbols and digits selected by ICU's locale and numbering-system fallback.
#[derive(Debug, Default)]
struct Capture {
    symbols: RefCell<Option<DataPayload<DecimalSymbolsV1>>>,
    digits: RefCell<Option<DataPayload<DecimalDigitsV1>>>,
}
impl DataProvider<DecimalSymbolsV1> for Capture {
    fn load(&self, req: DataRequest<'_>) -> Result<DataResponse<DecimalSymbolsV1>, DataError> {
        let response = icu_decimal::provider::Baked.load(req)?;
        *self.symbols.borrow_mut() = Some(response.payload.clone());
        Ok(response)
    }
}
impl DataProvider<DecimalDigitsV1> for Capture {
    fn load(&self, req: DataRequest<'_>) -> Result<DataResponse<DecimalDigitsV1>, DataError> {
        let response = icu_decimal::provider::Baked.load(req)?;
        *self.digits.borrow_mut() = Some(response.payload.clone());
        Ok(response)
    }
}

//! Choosing the form of a translation for a count, as Laravel Classic's `MessageSelector` does.

use std::cmp::Ordering;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque};
use std::fmt;

/// A count that chooses the form of a translation with [`choice!`](crate::lang::choice), such as
/// `3` in "There are 3 apples".
///
/// It's implemented for integers and floats, and for collections, which count their items:
///
/// ```no_run
/// use laravel::lang;
///
/// let apples = vec!["Fuji", "Gala"];
///
/// lang::choice!("There is one apple|There are many apples", 10);
/// lang::choice!("There is one apple|There are many apples", 1.5);
/// lang::choice!("There is one apple|There are many apples", &apples);
/// ```
///
/// It's sealed: other types count through a number or a collection, such as `cart.items.len()`.
///
/// ```compile_fail
/// struct Cart;
///
/// impl laravel::lang::Count for Cart {
///     fn __number(&self) -> laravel::lang::Number {
///         laravel::lang::Number::Integer(0)
///     }
/// }
/// ```
pub trait Count: sealed::Sealed {
    /// The number this count stands for.
    #[doc(hidden)]
    fn __number(&self) -> Number;
}

mod sealed {
    /// Keeps [`Count`](super::Count) to the types this module implements it for.
    pub trait Sealed {}
}

/// An integer or a float, compared with the conditions of a translation the way PHP compares them.
#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Number {
    Integer(i64),
    Float(f64),
}

macro_rules! integer_counts {
    ($($integer:ty),+) => {
        $(
            impl sealed::Sealed for $integer {}

            impl Count for $integer {
                fn __number(&self) -> Number {
                    Number::Integer(i64::from(*self))
                }
            }
        )+
    };
}

/// Integers that may not fit in an `i64`, which become floats when they don't, as in PHP.
macro_rules! wide_integer_counts {
    ($($integer:ty),+) => {
        $(
            impl sealed::Sealed for $integer {}

            impl Count for $integer {
                fn __number(&self) -> Number {
                    i64::try_from(*self).map_or_else(|_| Number::Float(*self as f64), Number::Integer)
                }
            }
        )+
    };
}

integer_counts!(i8, i16, i32, i64, u8, u16, u32);
wide_integer_counts!(i128, isize, u64, u128, usize);

impl sealed::Sealed for f32 {}

impl Count for f32 {
    fn __number(&self) -> Number {
        Number::Float(f64::from(*self))
    }
}

impl sealed::Sealed for f64 {}

impl Count for f64 {
    fn __number(&self) -> Number {
        Number::Float(*self)
    }
}

macro_rules! collection_counts {
    ($($collection:ty => [$($generic:ident),*]),+ $(,)?) => {
        $(
            impl<$($generic),*> sealed::Sealed for $collection {}

            impl<$($generic),*> Count for $collection {
                fn __number(&self) -> Number {
                    self.len().__number()
                }
            }
        )+
    };
}

collection_counts!(
    [T] => [T],
    Vec<T> => [T],
    VecDeque<T> => [T],
    HashSet<T, S> => [T, S],
    BTreeSet<T> => [T],
    HashMap<K, V, S> => [K, V, S],
    BTreeMap<K, V> => [K, V],
);

impl<T, const N: usize> sealed::Sealed for [T; N] {}

impl<T, const N: usize> Count for [T; N] {
    fn __number(&self) -> Number {
        N.__number()
    }
}

impl<T: Count + ?Sized> sealed::Sealed for &T {}

impl<T: Count + ?Sized> Count for &T {
    fn __number(&self) -> Number {
        (**self).__number()
    }
}

impl sealed::Sealed for Number {}

impl Count for Number {
    fn __number(&self) -> Number {
        *self
    }
}

/// The number as PHP writes it, which is how `:count` shows it: `10`, `1.5`, or `1.0E+25`.
impl fmt::Display for Number {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Integer(integer) => write!(formatter, "{integer}"),
            Self::Float(float) => formatter.write_str(&float_text(*float)),
        }
    }
}

impl Number {
    fn abs(self) -> Self {
        match self {
            Self::Integer(integer) => integer
                .checked_abs()
                .map_or(Self::Float((integer as f64).abs()), Self::Integer),
            Self::Float(float) => Self::Float(float.abs()),
        }
    }

    fn float(self) -> f64 {
        match self {
            Self::Integer(integer) => integer as f64,
            Self::Float(float) => float,
        }
    }

    /// PHP's `(int) $number`, which drops the fraction.
    fn integer(self) -> i64 {
        match self {
            Self::Integer(integer) => integer,
            Self::Float(float) => float as i64,
        }
    }

    fn is(self, value: i64) -> bool {
        match self {
            Self::Integer(integer) => integer == value,
            Self::Float(float) => float == value as f64,
        }
    }

    fn between(self, from: i64, to: i64) -> bool {
        self.float() >= from as f64 && self.float() <= to as f64
    }

    /// Compares the number with a condition's text, as PHP 8 compares a number with a string: as
    /// numbers when the text is numeric, and otherwise as the number's text with the condition's.
    fn compare(self, text: &str) -> Ordering {
        match numeric(text) {
            Some(Self::Integer(other)) if let Self::Integer(integer) = self => integer.cmp(&other),
            Some(other) => self.float().partial_cmp(&other.float()).unwrap_or(Ordering::Less),
            None => self.to_string().as_bytes().cmp(text.as_bytes()),
        }
    }

    fn equals(self, text: &str) -> bool {
        match numeric(text) {
            Some(Self::Integer(other)) if let Self::Integer(integer) = self => integer == other,
            Some(other) => self.float() == other.float(),
            None => self.to_string() == text,
        }
    }
}

/// The text as a number when PHP considers it numeric. A condition only holds `-`, `?`, digits,
/// `*`, `,`, and `.`, so this needs neither whitespace nor exponents.
fn numeric(text: &str) -> Option<Number> {
    let digits = text.strip_prefix('-').unwrap_or(text);
    let (whole, fraction) = digits
        .split_once('.')
        .map_or((digits, None), |(whole, fraction)| (whole, Some(fraction)));
    let all_digits = |part: &str| part.bytes().all(|byte| byte.is_ascii_digit());
    if !all_digits(whole)
        || !fraction.is_none_or(all_digits)
        || (whole.is_empty() && fraction.is_none_or(str::is_empty))
    {
        return None;
    }
    if fraction.is_none()
        && let Ok(integer) = text.parse::<i64>()
    {
        return Some(Number::Integer(integer));
    }

    format!("{text}0").parse::<f64>().ok().map(Number::Float)
}

/// A float as PHP writes it with its default `precision` of 14 significant digits.
fn float_text(float: f64) -> String {
    if float.is_nan() {
        return "NAN".to_owned();
    }
    if float.is_infinite() {
        return if float > 0.0 { "INF" } else { "-INF" }.to_owned();
    }
    if float == 0.0 {
        return if float.is_sign_negative() { "-0" } else { "0" }.to_owned();
    }

    let scientific = format!("{float:.13e}");
    let (mantissa, exponent) = scientific.split_once('e').unwrap_or((&scientific, "0"));
    let exponent: i32 = exponent.parse().unwrap_or(0);
    let negative = mantissa.starts_with('-');
    let digits: String = mantissa.chars().filter(char::is_ascii_digit).collect();
    let digits = digits.trim_end_matches('0');
    let digits = if digits.is_empty() { "0" } else { digits };
    let sign = if negative { "-" } else { "" };

    if !(-4..14).contains(&exponent) {
        let (first, rest) = digits.split_at(1);
        let rest = if rest.is_empty() { "0" } else { rest };
        let exponent_sign = if exponent < 0 { '-' } else { '+' };

        return format!("{sign}{first}.{rest}E{exponent_sign}{}", exponent.abs());
    }

    let point = exponent + 1;
    if point <= 0 {
        let zeros = "0".repeat(point.unsigned_abs() as usize);
        format!("{sign}0.{zeros}{digits}")
    } else if point as usize >= digits.len() {
        let zeros = "0".repeat(point as usize - digits.len());
        format!("{sign}{digits}{zeros}")
    } else {
        let (whole, fraction) = digits.split_at(point as usize);
        format!("{sign}{whole}.{fraction}")
    }
}

/// Chooses the form of `line` for `number` in `locale`.
///
/// The forms are separated by `|`. A form may start with a condition: `{0}` for an exact number,
/// or `[1,19]` and `[20,*]` for a range. The first form whose condition matches wins. Otherwise
/// the language's plural rule picks a form by its position, such as the first for one and the
/// second for others in English, or the first form when there is no such position.
#[doc(hidden)]
#[must_use]
pub fn select(line: &str, number: Number, locale: &str) -> String {
    let segments: Vec<&str> = line.split('|').collect();

    if let Some(value) = segments.iter().find_map(|segment| extract(segment, number)) {
        return value.trim_matches(PHP_TRIM).to_owned();
    }

    let segments: Vec<&str> = segments
        .iter()
        .map(|segment| condition(segment).map_or(*segment, |(_, value)| value))
        .collect();
    let index = plural_index(locale, number);

    if segments.len() == 1 {
        return segments[0].to_owned();
    }

    segments.get(index).unwrap_or(&segments[0]).to_string()
}

/// The characters PHP's `trim` removes.
const PHP_TRIM: &[char] = &[' ', '\t', '\n', '\r', '\0', '\x0B'];

/// The whitespace a PCRE `\s` matches.
const PCRE_SPACE: &[char] = &[' ', '\t', '\n', '\x0B', '\x0C', '\r'];

/// Splits a segment that starts with a condition, such as `{0}` or `[1,19]`, into the condition
/// and the rest of the text.
fn condition(segment: &str) -> Option<(&str, &str)> {
    let rest = segment.trim_start_matches(PCRE_SPACE).strip_prefix(['{', '['])?;
    let rest = rest.trim_start_matches(PCRE_SPACE);
    let end = rest
        .find(|c: char| !matches!(c, '-' | '?' | '0'..='9' | '|' | '*' | ',' | '.'))
        .unwrap_or(rest.len());
    let (condition, rest) = rest.split_at(end);
    let rest = rest.trim_start_matches(PCRE_SPACE).strip_prefix(['}', ']'])?;

    Some((condition, rest))
}

/// The segment's text when its condition matches the number.
fn extract(segment: &str, number: Number) -> Option<&str> {
    let (condition, value) = condition(segment)?;

    // Classic's three checks: `[n,*]`, `[*,n]`, then both bounds, each compared the PHP way.
    if let Some((from, to)) = condition.split_once(',')
        && ((to == "*" && number.compare(from).is_ge())
            || (from == "*" && number.compare(to).is_le())
            || (number.compare(from).is_ge() && number.compare(to).is_le()))
    {
        return Some(value);
    }

    number.equals(condition).then_some(value)
}

/// The position of the plural form for `number` in `locale`, using the rules Laravel Classic
/// uses, which come from the Zend Framework (2010-09-25, new BSD license, Copyright (c) 2005-2010
/// Zend Technologies USA Inc.). Locales are matched ignoring case and `-` versus `_`.
#[doc(hidden)]
#[must_use]
#[expect(clippy::too_many_lines, reason = "one arm per locale, as in Laravel Classic")]
pub fn plural_index(locale: &str, number: Number) -> usize {
    let n = number.abs();
    let i = n.integer();

    match locale.replace('-', "_").to_lowercase().as_str() {
        "az" | "az_az" | "bo" | "bo_cn" | "bo_in" | "dz" | "dz_bt" | "id" | "id_id" | "ja" | "ja_jp" | "jv" | "ka"
        | "ka_ge" | "km" | "km_kh" | "kn" | "kn_in" | "ko" | "ko_kr" | "ms" | "ms_my" | "th" | "th_th" | "tr"
        | "tr_cy" | "tr_tr" | "vi" | "vi_vn" | "zh" | "zh_cn" | "zh_hk" | "zh_sg" | "zh_tw" => 0,
        "af" | "af_za" | "bn" | "bn_bd" | "bn_in" | "bg" | "bg_bg" | "ca" | "ca_ad" | "ca_es" | "ca_fr" | "ca_it"
        | "da" | "da_dk" | "de" | "de_at" | "de_be" | "de_ch" | "de_de" | "de_li" | "de_lu" | "el" | "el_cy"
        | "el_gr" | "en" | "en_ag" | "en_au" | "en_bw" | "en_ca" | "en_dk" | "en_gb" | "en_hk" | "en_ie" | "en_in"
        | "en_ng" | "en_nz" | "en_ph" | "en_sg" | "en_us" | "en_za" | "en_zm" | "en_zw" | "eo" | "eo_us" | "es"
        | "es_ar" | "es_bo" | "es_cl" | "es_co" | "es_cr" | "es_cu" | "es_do" | "es_ec" | "es_es" | "es_gt"
        | "es_hn" | "es_mx" | "es_ni" | "es_pa" | "es_pe" | "es_pr" | "es_py" | "es_sv" | "es_us" | "es_uy"
        | "es_ve" | "et" | "et_ee" | "eu" | "eu_es" | "eu_fr" | "fa" | "fa_ir" | "fi" | "fi_fi" | "fo" | "fo_fo"
        | "fur" | "fur_it" | "fy" | "fy_de" | "fy_nl" | "gl" | "gl_es" | "gu" | "gu_in" | "ha" | "ha_ng" | "he"
        | "he_il" | "hu" | "hu_hu" | "is" | "is_is" | "it" | "it_ch" | "it_it" | "ku" | "ku_tr" | "lb" | "lb_lu"
        | "ml" | "ml_in" | "mn" | "mn_mn" | "mr" | "mr_in" | "nah" | "nb" | "nb_no" | "ne" | "ne_np" | "nl"
        | "nl_aw" | "nl_be" | "nl_nl" | "nn" | "nn_no" | "no" | "om" | "om_et" | "om_ke" | "or" | "or_in" | "pa"
        | "pa_in" | "pa_pk" | "pap" | "pap_an" | "pap_aw" | "pap_cw" | "ps" | "ps_af" | "pt" | "pt_br" | "pt_pt"
        | "so" | "so_dj" | "so_et" | "so_ke" | "so_so" | "sq" | "sq_al" | "sq_mk" | "sv" | "sv_fi" | "sv_se" | "sw"
        | "sw_ke" | "sw_tz" | "ta" | "ta_in" | "ta_lk" | "te" | "te_in" | "tk" | "tk_tm" | "ur" | "ur_in" | "ur_pk"
        | "zu" | "zu_za" => usize::from(!n.is(1)),
        "am" | "am_et" | "bh" | "fil" | "fil_ph" | "fr" | "fr_be" | "fr_ca" | "fr_ch" | "fr_fr" | "fr_lu" | "gun"
        | "hi" | "hi_in" | "hy" | "hy_am" | "ln" | "ln_cd" | "mg" | "mg_mg" | "nso" | "nso_za" | "ti" | "ti_er"
        | "ti_et" | "wa" | "wa_be" | "xbr" => usize::from(!(n.is(0) || n.is(1))),
        "be" | "be_by" | "bs" | "bs_ba" | "hr" | "hr_hr" | "ru" | "ru_ru" | "ru_ua" | "sr" | "sr_me" | "sr_rs"
        | "uk" | "uk_ua" => {
            if i % 10 == 1 && i % 100 != 11 {
                0
            } else if (2..=4).contains(&(i % 10)) && (i % 100 < 10 || i % 100 >= 20) {
                1
            } else {
                2
            }
        }
        "cs" | "cs_cz" | "sk" | "sk_sk" => {
            if n.is(1) {
                0
            } else if n.between(2, 4) {
                1
            } else {
                2
            }
        }
        "ga" | "ga_ie" => {
            if n.is(1) {
                0
            } else if n.is(2) {
                1
            } else {
                2
            }
        }
        "lt" | "lt_lt" => {
            if i % 10 == 1 && i % 100 != 11 {
                0
            } else if i % 10 >= 2 && (i % 100 < 10 || i % 100 >= 20) {
                1
            } else {
                2
            }
        }
        "sl" | "sl_si" => match i % 100 {
            1 => 0,
            2 => 1,
            3 | 4 => 2,
            _ => 3,
        },
        "mk" | "mk_mk" => usize::from(i % 10 != 1),
        "mt" | "mt_mt" => {
            if n.is(1) {
                0
            } else if n.is(0) || (i % 100 > 1 && i % 100 < 11) {
                1
            } else if i % 100 > 10 && i % 100 < 20 {
                2
            } else {
                3
            }
        }
        "lv" | "lv_lv" => {
            if n.is(0) {
                0
            } else if i % 10 == 1 && i % 100 != 11 {
                1
            } else {
                2
            }
        }
        "pl" | "pl_pl" => {
            if n.is(1) {
                0
            } else if (2..=4).contains(&(i % 10)) && (i % 100 < 12 || i % 100 > 14) {
                1
            } else {
                2
            }
        }
        "cy" | "cy_gb" => {
            if n.is(1) {
                0
            } else if n.is(2) {
                1
            } else if n.is(8) || n.is(11) {
                2
            } else {
                3
            }
        }
        "ro" | "ro_ro" => {
            if n.is(1) {
                0
            } else if n.is(0) || (i % 100 > 0 && i % 100 < 20) {
                1
            } else {
                2
            }
        }
        "ar" | "ar_ae" | "ar_bh" | "ar_dz" | "ar_eg" | "ar_in" | "ar_iq" | "ar_jo" | "ar_kw" | "ar_lb" | "ar_ly"
        | "ar_ma" | "ar_om" | "ar_qa" | "ar_sa" | "ar_sd" | "ar_ss" | "ar_sy" | "ar_tn" | "ar_ye" => {
            if n.is(0) {
                0
            } else if n.is(1) {
                1
            } else if n.is(2) {
                2
            } else if (3..=10).contains(&(i % 100)) {
                3
            } else if (11..=99).contains(&(i % 100)) {
                4
            } else {
                5
            }
        }
        _ => 0,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn chosen(line: &str, number: impl Count, locale: &str) -> String {
        select(line, number.__number(), locale)
    }

    /// Laravel Classic's `TranslationMessageSelectorTest::chooseTestData`, case by case.
    #[test]
    fn choose() {
        let cases: &[(&str, &str, Number)] = &[
            ("first", "first", Number::Integer(1)),
            ("first", "first", Number::Integer(10)),
            ("first", "first|second", Number::Integer(1)),
            ("second", "first|second", Number::Integer(10)),
            ("second", "first|second", Number::Integer(0)),
            ("first", "{0}  first|{1}second", Number::Integer(0)),
            ("first", "{1}first|{2}second", Number::Integer(1)),
            ("second", "{1}first|{2}second", Number::Integer(2)),
            ("first", "{2}first|{1}second", Number::Integer(2)),
            ("second", "{9}first|{10}second", Number::Integer(0)),
            ("first", "{9}first|{10}second", Number::Integer(1)),
            ("", "{0}|{1}second", Number::Integer(0)),
            ("", "{0}first|{1}", Number::Integer(1)),
            ("second", "{1.3}first|{2.3}second", Number::Float(0.3)),
            ("first", "{1.3}first|{2.3}second", Number::Float(1.3)),
            ("second", "{1.3}first|{2.3}second", Number::Float(2.3)),
            (
                "first\n            line",
                "{1}first\n            line|{2}second",
                Number::Integer(1),
            ),
            (
                "first \n\n            line",
                "{1}first \n\n            line|{2}second",
                Number::Integer(1),
            ),
            ("first", "{0}  first|[1,9]second", Number::Integer(0)),
            ("second", "{0}first|[1,9]second", Number::Integer(1)),
            ("second", "{0}first|[1,9]second", Number::Integer(10)),
            ("first", "{0}first|[2,9]second", Number::Integer(1)),
            ("second", "[4,*]first|[1,3]second", Number::Integer(1)),
            ("first", "[4,*]first|[1,3]second", Number::Integer(100)),
            ("second", "[1,5]first|[6,10]second", Number::Integer(7)),
            ("first", "[*,4]first|[5,*]second", Number::Integer(1)),
            ("second", "[5,*]first|[*,4]second", Number::Integer(1)),
            ("second", "[5,*]first|[*,4]second", Number::Integer(0)),
            ("first", "{0}first|[1,3]second|[4,*]third", Number::Integer(0)),
            ("second", "{0}first|[1,3]second|[4,*]third", Number::Integer(1)),
            ("third", "{0}first|[1,3]second|[4,*]third", Number::Integer(9)),
            ("first", "[*,-1]first|{0}second|[1,*]third", Number::Integer(-4)),
            ("first", "[*,-1] first|{0} second|[1,*] third", Number::Integer(-4)),
            ("second", "[*,-1]first|{0}second|[1,*]third", Number::Integer(0)),
            ("second", "[*,-1] first|{0} second|[1,*] third", Number::Integer(0)),
            ("third", "[*,-1]first|{0}second|[1,*]third", Number::Integer(9)),
            ("first", "[-5,-1]first|{0}second|[1,*]third", Number::Integer(-4)),
            ("first", "first|second|third", Number::Integer(1)),
            ("second", "first|second|third", Number::Integer(9)),
            ("second", "first|second|third", Number::Integer(0)),
            ("first", "{0}  first | { 1 } second", Number::Integer(0)),
            ("second", "{0}  first | { 1 } second", Number::Integer(1)),
            ("first", "[4,*]first | [1,3]second", Number::Integer(100)),
            ("second", "[4,*]first | [1,3]second", Number::Integer(1)),
            (
                "[first](//example.com)",
                "[first](//example.com)|[second](//test.com)",
                Number::Integer(1),
            ),
            (
                "[second](//test.com)",
                "[first](//example.com)|[second](//test.com)",
                Number::Integer(2),
            ),
            (
                "[first](//example.com)",
                "{0}[first](//example.com)|{1}[second](//test.com)",
                Number::Integer(0),
            ),
            (
                "[second](//test.com)",
                "{0}[first](//example.com)|{1}[second](//test.com)",
                Number::Integer(1),
            ),
            (
                "[first](//example.com)",
                "{0}[first](//example.com)|[2,*][second](//test.com)",
                Number::Integer(0),
            ),
            (
                "[first](//example.com)",
                "{0}[first](//example.com)|[2,*][second](//test.com)",
                Number::Integer(1),
            ),
            (
                "[second](//test.com)",
                "{0}[first](//example.com)|[2,*][second](//test.com)",
                Number::Integer(10),
            ),
            (
                "[first](//example.com)",
                "{0}[first](//example.com)|{2.3}[second](//test.com)",
                Number::Integer(0),
            ),
            (
                "[first](//example.com)",
                "{0}[first](//example.com)|{2.3}[second](//test.com)",
                Number::Integer(1),
            ),
            (
                "[second](//test.com)",
                "{0}[first](//example.com)|{2.3}[second](//test.com)",
                Number::Float(2.3),
            ),
        ];

        for (expected, line, number) in cases {
            assert_eq!(select(line, *number, "en"), *expected, "{line:?} with {number:?}");
        }
    }

    #[test]
    fn choose_with_float_does_not_trigger_deprecation() {
        assert_eq!(chosen("{0} zero|{1} one|[2,*] many", 2.75, "pl"), "many");
    }

    #[test]
    fn choose_pluralizes_floats() {
        assert_eq!(chosen("singular|plural", 0.5, "en"), "plural");
    }

    #[test]
    fn choose_uses_absolute_value_for_plural_rules() {
        assert_eq!(chosen("item|items", -1, "en"), "item");
        assert_eq!(chosen("item|items", -2, "en"), "items");

        assert_eq!(chosen("файл|файла|файлов", -1, "ru"), "файл");
        assert_eq!(chosen("файл|файла|файлов", -2, "ru"), "файла");
        assert_eq!(chosen("файл|файла|файлов", -5, "ru"), "файлов");
        assert_eq!(chosen("файл|файла|файлов", -21, "ru"), "файл");

        assert_eq!(chosen("{-1} minus one|[*,*] other", -1, "en"), "minus one");
    }

    #[test]
    fn untrimmed_forms_keep_their_spaces_like_classic() {
        assert_eq!(chosen("first | second", 2, "en"), " second");
        assert_eq!(chosen("{0} none | many", 2, "en"), " many");
        assert_eq!(
            chosen("[1, 3] few|many", 2, "en"),
            "many",
            "a space after the comma isn't a range"
        );
    }

    #[test]
    fn a_missing_form_is_the_first_one() {
        assert_eq!(chosen("one|few", 5, "ru"), "one");
        assert_eq!(chosen("only", 5, "ru"), "only");
    }

    #[test]
    fn counts_are_numbers_or_collections() {
        assert_eq!(3_u8.__number(), Number::Integer(3));
        assert_eq!(u64::MAX.__number(), Number::Float(u64::MAX as f64));
        assert_eq!(1.5_f32.__number(), Number::Float(1.5));
        assert_eq!(vec![1, 2, 3].__number(), Number::Integer(3));
        assert_eq!([(); 2].__number(), Number::Integer(2));
        let slice: &[i32] = &[1, 2];
        assert_eq!(slice.__number(), Number::Integer(2));
        assert_eq!(HashMap::from([(1, 2)]).__number(), Number::Integer(1));
    }

    #[test]
    fn numbers_are_written_like_php() {
        for (number, text) in [
            (Number::Integer(-12), "-12"),
            (Number::Float(2.0), "2"),
            (Number::Float(1.5), "1.5"),
            (Number::Float(0.1 + 0.2), "0.3"),
            (Number::Float(-0.000_05), "-5.0E-5"),
            (Number::Float(0.0001), "0.0001"),
            (Number::Float(1e14), "1.0E+14"),
            (Number::Float(12_345_678_901_234.0), "12345678901234"),
            (Number::Float(1.25e20), "1.25E+20"),
            (Number::Float(f64::INFINITY), "INF"),
        ] {
            assert_eq!(number.to_string(), text);
        }
    }

    /// Each rule's forms, checked against Laravel Classic's `MessageSelector::getPluralIndex`.
    #[test]
    fn plural_rules_match_classic() {
        let numbers = [
            0, 1, 2, 3, 4, 5, 6, 7, 8, 11, 12, 14, 19, 21, 22, 25, 101, 102, 111, 112, 1001,
        ];
        let rules: &[(&str, [usize; 21])] = &[
            ("ja", [0; 21]),
            ("en", [1, 0, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1]),
            ("fr", [0, 0, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1]),
            ("ru", [2, 0, 1, 1, 1, 2, 2, 2, 2, 2, 2, 2, 2, 0, 1, 2, 0, 1, 2, 2, 0]),
            ("cs", [2, 0, 1, 1, 1, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2]),
            ("ga", [2, 0, 1, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2]),
            ("lt", [2, 0, 1, 1, 1, 1, 1, 1, 1, 2, 2, 2, 2, 0, 1, 1, 0, 1, 2, 2, 0]),
            ("sl", [3, 0, 1, 2, 2, 3, 3, 3, 3, 3, 3, 3, 3, 3, 3, 3, 0, 1, 3, 3, 0]),
            ("mk", [1, 0, 1, 1, 1, 1, 1, 1, 1, 0, 1, 1, 1, 0, 1, 1, 0, 1, 0, 1, 0]),
            ("mt", [1, 0, 1, 1, 1, 1, 1, 1, 1, 2, 2, 2, 2, 3, 3, 3, 3, 1, 2, 2, 3]),
            ("lv", [0, 1, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 1, 2, 2, 1, 2, 2, 2, 1]),
            ("pl", [2, 0, 1, 1, 1, 2, 2, 2, 2, 2, 2, 2, 2, 2, 1, 2, 2, 1, 2, 2, 2]),
            ("cy", [3, 0, 1, 3, 3, 3, 3, 3, 2, 2, 3, 3, 3, 3, 3, 3, 3, 3, 3, 3, 3]),
            ("ro", [1, 0, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 2, 2, 2, 1, 1, 1, 1, 1]),
            ("ar", [0, 1, 2, 3, 3, 3, 3, 3, 3, 4, 4, 4, 4, 4, 4, 4, 5, 5, 4, 4, 5]),
            ("xx", [0; 21]),
        ];

        for (locale, expected) in rules {
            let actual: Vec<usize> = numbers
                .iter()
                .map(|number| plural_index(locale, Number::Integer(*number)))
                .collect();
            assert_eq!(actual, expected, "{locale}");
        }
    }

    #[test]
    fn locales_match_ignoring_case_and_separator() {
        assert_eq!(plural_index("pt_BR", Number::Integer(2)), 1);
        assert_eq!(plural_index("pt-br", Number::Integer(2)), 1);
        assert_eq!(plural_index("RU_ru", Number::Integer(5)), 2);
        assert_eq!(
            plural_index("es_419", Number::Integer(2)),
            0,
            "Classic has no rule for es_419"
        );
    }
}

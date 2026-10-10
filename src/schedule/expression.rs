use cronexpr::Crontab;
use jiff::{Timestamp, Zoned};

pub(super) struct Expression(Vec<Crontab>);

impl Expression {
    pub(super) fn parse(fields: &[String; 5], timezone: &str) -> Result<Self, String> {
        let parse = |fields: &[String; 5]| {
            cronexpr::parse_crontab(&format!("{} {timezone}", fields.join(" "))).map_err(|error| error.to_string())
        };

        // Separate restricted day fields so wildcard steps retain union semantics...
        if fields[2] != "*" && fields[4] != "*" {
            let mut month_days = fields.clone();
            month_days[4] = "*".to_owned();
            let mut week_days = fields.clone();
            week_days[2] = "*".to_owned();
            Ok(Self(vec![parse(&month_days)?, parse(&week_days)?]))
        } else {
            Ok(Self(vec![parse(fields)?]))
        }
    }

    pub(super) fn matches(&self, timestamp: Timestamp) -> bool {
        self.0
            .iter()
            .any(|expression| expression.matches(timestamp).unwrap_or(false))
    }

    pub(super) fn next(&self, timestamp: Timestamp) -> Option<Zoned> {
        self.0
            .iter()
            .filter_map(|expression| expression.find_next(timestamp).ok())
            .min_by_key(Zoned::timestamp)
    }
}

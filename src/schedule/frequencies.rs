use super::Task;
use super::task::parse_time;

macro_rules! frequency {
    ($name:ident, $description:literal, $field:expr, $value:literal) => {
        #[doc = $description]
        pub fn $name(&mut self) -> &mut Self {
            self.field($field, $value)
        }
    };
}

impl Task {
    /// Replace the five-field minute cron expression. Seconds and years are not accepted.
    /// Restricted day-of-month and day-of-week fields match either field, not both.
    ///
    /// ```
    /// laravel::Application::configure().with_schedule(|schedule, _| {
    ///     schedule.call(|| async {}).cron("*/5 8-17 * * MON-FRI");
    /// });
    /// ```
    pub fn cron(&mut self, expression: impl AsRef<str>) -> &mut Self {
        match expression
            .as_ref()
            .split_whitespace()
            .map(str::to_owned)
            .collect::<Vec<_>>()
            .try_into()
        {
            Ok(fields) => self.fields = fields,
            Err(_) => self.invalid = Some("cron expressions must contain exactly five fields".to_owned()),
        }
        self
    }

    frequency!(every_minute, "Run every minute.", 0, "*");
    /// Repeat every second within each eligible minute.
    ///
    /// ```
    /// laravel::Application::configure().with_schedule(|schedule, _| {
    ///     schedule.call(|| async {}).every_second().weekdays();
    /// });
    /// ```
    pub fn every_second(&mut self) -> &mut Self {
        self.repeat_every(1)
    }

    /// Repeat every two seconds within each eligible minute.
    pub fn every_two_seconds(&mut self) -> &mut Self {
        self.repeat_every(2)
    }

    /// Repeat every five seconds within each eligible minute.
    pub fn every_five_seconds(&mut self) -> &mut Self {
        self.repeat_every(5)
    }

    /// Repeat every ten seconds within each eligible minute.
    pub fn every_ten_seconds(&mut self) -> &mut Self {
        self.repeat_every(10)
    }

    /// Repeat every fifteen seconds within each eligible minute.
    pub fn every_fifteen_seconds(&mut self) -> &mut Self {
        self.repeat_every(15)
    }

    /// Repeat every twenty seconds within each eligible minute.
    pub fn every_twenty_seconds(&mut self) -> &mut Self {
        self.repeat_every(20)
    }

    /// Repeat every thirty seconds within each eligible minute.
    pub fn every_thirty_seconds(&mut self) -> &mut Self {
        self.repeat_every(30)
    }

    fn repeat_every(&mut self, seconds: u8) -> &mut Self {
        self.repeat_seconds = Some(seconds);
        self.every_minute()
    }

    frequency!(
        every_two_minutes,
        "Run every two minutes, starting at minute zero.",
        0,
        "*/2"
    );
    frequency!(
        every_three_minutes,
        "Run every three minutes, starting at minute zero.",
        0,
        "*/3"
    );
    frequency!(
        every_four_minutes,
        "Run every four minutes, starting at minute zero.",
        0,
        "*/4"
    );
    frequency!(
        every_five_minutes,
        "Run every five minutes, starting at minute zero.",
        0,
        "*/5"
    );
    frequency!(
        every_ten_minutes,
        "Run every ten minutes, starting at minute zero.",
        0,
        "*/10"
    );
    frequency!(
        every_fifteen_minutes,
        "Run every fifteen minutes, starting at minute zero.",
        0,
        "*/15"
    );
    frequency!(
        every_thirty_minutes,
        "Run every thirty minutes, starting at minute zero.",
        0,
        "*/30"
    );
    frequency!(
        weekdays,
        "Restrict the day-of-week field to Monday through Friday.",
        4,
        "1-5"
    );
    frequency!(
        weekends,
        "Restrict the day-of-week field to Saturday and Sunday.",
        4,
        "0,6"
    );
    frequency!(sundays, "Restrict the day-of-week field to Sunday.", 4, "0");
    frequency!(mondays, "Restrict the day-of-week field to Monday.", 4, "1");
    frequency!(tuesdays, "Restrict the day-of-week field to Tuesday.", 4, "2");
    frequency!(wednesdays, "Restrict the day-of-week field to Wednesday.", 4, "3");
    frequency!(thursdays, "Restrict the day-of-week field to Thursday.", 4, "4");
    frequency!(fridays, "Restrict the day-of-week field to Friday.", 4, "5");
    frequency!(saturdays, "Restrict the day-of-week field to Saturday.", 4, "6");

    /// Run at the start of every hour.
    pub fn hourly(&mut self) -> &mut Self {
        self.hourly_at(0)
    }

    /// Run every hour at this minute (0–59).
    pub fn hourly_at(&mut self, minute: u8) -> &mut Self {
        self.field(0, minute.to_string()).field(1, "*")
    }

    /// Run every two hours, at minute zero.
    pub fn every_two_hours(&mut self) -> &mut Self {
        self.field(0, "0").field(1, "*/2")
    }

    /// Run every three hours, at minute zero.
    pub fn every_three_hours(&mut self) -> &mut Self {
        self.field(0, "0").field(1, "*/3")
    }

    /// Run every four hours, at minute zero.
    pub fn every_four_hours(&mut self) -> &mut Self {
        self.field(0, "0").field(1, "*/4")
    }

    /// Run every six hours, at minute zero.
    pub fn every_six_hours(&mut self) -> &mut Self {
        self.field(0, "0").field(1, "*/6")
    }

    /// Run daily at midnight.
    pub fn daily(&mut self) -> &mut Self {
        self.daily_at("00:00")
    }

    /// Run daily at a UTC `HH:MM` time.
    pub fn daily_at(&mut self, time: impl AsRef<str>) -> &mut Self {
        self.at(time)
    }

    /// Replace the hour and minute fields without changing day or month fields.
    pub fn at(&mut self, time: impl AsRef<str>) -> &mut Self {
        match parse_time(time.as_ref()) {
            Ok(time) => {
                self.field(0, time.minute().to_string())
                    .field(1, time.hour().to_string());
            }
            Err(error) => self.invalid = Some(error),
        }
        self
    }

    /// Run at two hours each day, at minute zero. Hours are 0–23.
    pub fn twice_daily(&mut self, first: u8, second: u8) -> &mut Self {
        self.twice_daily_at(first, second, 0)
    }

    /// Run at two hours each day, at the given minute (0–59).
    pub fn twice_daily_at(&mut self, first: u8, second: u8, minute: u8) -> &mut Self {
        self.field(0, minute.to_string()).field(1, format!("{first},{second}"))
    }

    /// Run every Sunday at midnight.
    pub fn weekly(&mut self) -> &mut Self {
        self.daily().sundays()
    }

    /// Run weekly on a day (0 is Sunday, 6 is Saturday), at a UTC `HH:MM` time.
    pub fn weekly_on(&mut self, day: u8, time: impl AsRef<str>) -> &mut Self {
        self.days([day]).at(time)
    }

    /// Replace the day-of-week field. Days are 0–6; 7 also represents Sunday.
    pub fn days(&mut self, days: impl IntoIterator<Item = u8>) -> &mut Self {
        self.field(4, list(days))
    }

    /// Run on the first day of each month at midnight.
    pub fn monthly(&mut self) -> &mut Self {
        self.monthly_on(1, "00:00")
    }

    /// Run monthly on a day (1–31), at a UTC `HH:MM` time.
    pub fn monthly_on(&mut self, day: u8, time: impl AsRef<str>) -> &mut Self {
        self.field(2, day.to_string()).at(time)
    }

    /// Run at midnight on specific days of each month (1–31). Chain [`at`](Self::at) for another time.
    ///
    /// ```
    /// laravel::Application::configure().with_schedule(|schedule, _| {
    ///     schedule.command("inspire").days_of_month([1, 15]).at("09:30");
    /// });
    /// ```
    pub fn days_of_month(&mut self, days: impl IntoIterator<Item = u8>) -> &mut Self {
        self.daily().field(2, list(days))
    }

    /// Run on two days of each month, at a UTC `HH:MM` time.
    pub fn twice_monthly(&mut self, first: u8, second: u8, time: impl AsRef<str>) -> &mut Self {
        self.days_of_month([first, second]).at(time)
    }

    /// Run on the last day of each month, at a UTC `HH:MM` time.
    pub fn last_day_of_month(&mut self, time: impl AsRef<str>) -> &mut Self {
        self.field(2, "L").at(time)
    }

    /// Run on the first day of January, April, July and October, at midnight.
    pub fn quarterly(&mut self) -> &mut Self {
        self.quarterly_on(1, "00:00")
    }

    /// Run on a day of January, April, July and October, at a UTC `HH:MM` time.
    pub fn quarterly_on(&mut self, day: u8, time: impl AsRef<str>) -> &mut Self {
        self.monthly_on(day, time).field(3, "1,4,7,10")
    }

    /// Run on January 1st at midnight.
    pub fn yearly(&mut self) -> &mut Self {
        self.yearly_on(1, 1, "00:00")
    }

    /// Run yearly on a month (1–12) and day (1–31), at a UTC `HH:MM` time.
    pub fn yearly_on(&mut self, month: u8, day: u8, time: impl AsRef<str>) -> &mut Self {
        self.monthly_on(day, time).field(3, month.to_string())
    }

    fn field(&mut self, field: usize, value: impl Into<String>) -> &mut Self {
        self.fields[field] = value.into();
        self
    }
}

fn list(values: impl IntoIterator<Item = u8>) -> String {
    values
        .into_iter()
        .map(|value| value.to_string())
        .collect::<Vec<_>>()
        .join(",")
}

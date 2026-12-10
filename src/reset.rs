use chrono::{DateTime, TimeZone, Utc};
use croner::Cron;
use serde::{Deserialize, Deserializer, Serialize, de};

const MIDNIGHT: &str = "0 0 * * *";

pub struct Schedule {
    expression: String,
    cron: Cron,
}

impl Schedule {
    pub fn expression(&self) -> &str {
        &self.expression
    }
    pub fn daily() -> Option<Self> {
        Some(Self {
            expression: MIDNIGHT.into(),
            cron: MIDNIGHT.parse().expect("valid midnight cron expression"),
        })
    }

    pub fn period_at<Tz: TimeZone>(&self, now: &DateTime<Tz>) -> Option<Period> {
        let boundary = self
            .cron
            .find_previous_occurrence(now, true)
            .ok()?
            .timestamp();
        Some(Period {
            expression: self.expression.clone(),
            boundary,
        })
    }
}

impl<'de> Deserialize<'de> for Schedule {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let input = String::deserialize(deserializer)?;
        let fields = input.split_whitespace().collect::<Vec<_>>();
        if fields.len() != 5 {
            return Err(de::Error::custom(
                "reset_cron 需要五段 crontab 表达式：分 时 日 月 星期",
            ));
        }
        let expression = fields.join(" ").to_ascii_uppercase();
        let cron: Cron = expression
            .parse()
            .map_err(|err| de::Error::custom(format!("reset_cron 无效：{err}")))?;
        cron.find_next_occurrence(&DateTime::<Utc>::UNIX_EPOCH, true)
            .map_err(|_| de::Error::custom("reset_cron 没有可执行的日期"))?;
        Ok(Self { expression, cron })
    }
}

#[derive(Deserialize, Serialize, PartialEq, Eq)]
pub struct Period {
    expression: String,
    boundary: i64,
}

impl Period {
    pub fn should_replace(&self, previous: &Self) -> bool {
        self.expression != previous.expression || self.boundary > previous.boundary
    }

    pub fn elapsed_since(&self, previous: &Self) -> bool {
        self.expression == previous.expression && self.boundary > previous.boundary
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::FixedOffset;
    use serde_json::json;

    #[test]
    fn five_field_crontab_uses_local_hours_and_supports_steps_and_weekdays() {
        let schedule: Schedule = serde_json::from_value(json!("*/15 9-17 * * mon-fri")).unwrap();
        let local = FixedOffset::east_opt(8 * 3600).unwrap();
        let time = |day, hour, minute, second| {
            local
                .with_ymd_and_hms(2026, 12, day, hour, minute, second)
                .unwrap()
        };
        let expected = time(4, 17, 45, 0);
        assert_eq!(
            schedule.period_at(&time(6, 18, 1, 20)).unwrap().boundary,
            expected.timestamp()
        );
        let exact = time(7, 9, 0, 0);
        assert_eq!(
            schedule.period_at(&exact).unwrap().boundary,
            exact.timestamp()
        );
        assert_eq!(
            schedule.period_at(&time(7, 9, 0, 1)).unwrap().boundary,
            exact.timestamp()
        );
    }

    #[test]
    fn only_valid_five_field_schedules_are_accepted() {
        for input in ["0 0 * *", "0 0 0 * * *", "60 0 * * *", "0 0 30 FEB *"] {
            assert!(
                serde_json::from_value::<Schedule>(json!(input)).is_err(),
                "{input}"
            );
        }
    }
}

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
    pub fn parse(input: &str) -> Result<Self, String> {
        let fields = input.split_whitespace().collect::<Vec<_>>();
        if fields.len() != 5 {
            return Err("需要五段 crontab 表达式".into());
        }
        let expression = fields.join(" ").to_ascii_uppercase();
        let cron: Cron = expression
            .parse()
            .map_err(|err| format!("表达式无效：{err}"))?;
        cron.find_next_occurrence(&DateTime::<Utc>::UNIX_EPOCH, true)
            .map_err(|_| "没有可执行的日期".to_owned())?;
        Ok(Self { expression, cron })
    }

    pub fn next<Tz: TimeZone>(&self, now: &DateTime<Tz>) -> Option<DateTime<Tz>> {
        self.cron.find_next_occurrence(now, false).ok()
    }

    #[cfg(test)]
    pub fn period_at<Tz: TimeZone>(&self, now: &DateTime<Tz>) -> Option<Period> {
        let boundary = self.previous(now)?;
        Some(Period {
            expression: self.expression.clone(),
            boundary,
        })
    }

    fn previous<Tz: TimeZone>(&self, now: &DateTime<Tz>) -> Option<i64> {
        Some(
            self.cron
                .find_previous_occurrence(now, true)
                .ok()?
                .timestamp(),
        )
    }
}

impl<'de> Deserialize<'de> for Schedule {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let input = String::deserialize(deserializer)?;
        Self::parse(&input).map_err(|err| de::Error::custom(format!("reset_cron：{err}")))
    }
}

#[derive(Deserialize)]
#[serde(untagged)]
pub enum Schedules {
    One(Schedule),
    Many(Vec<Schedule>),
}

impl Schedules {
    pub fn daily() -> Option<Self> {
        Some(Self::One(
            Schedule::parse(MIDNIGHT).expect("valid midnight cron expression"),
        ))
    }

    pub fn entries(&self) -> &[Schedule] {
        match self {
            Self::One(schedule) => std::slice::from_ref(schedule),
            Self::Many(schedules) => schedules,
        }
    }

    pub fn period_at<Tz: TimeZone>(&self, now: &DateTime<Tz>) -> Option<Period> {
        let entries = self.entries();
        let boundary = entries
            .iter()
            .filter_map(|schedule| schedule.previous(now))
            .max()?;
        let mut expressions: Vec<_> = entries.iter().map(Schedule::expression).collect();
        expressions.sort_unstable();
        expressions.dedup();
        Some(Period {
            expression: expressions.join("\n"),
            boundary,
        })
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

    #[test]
    fn multiple_weekly_crons_form_one_timeline_regardless_of_order() {
        let schedules: Schedules =
            serde_json::from_value(json!(["0 14 * * MON", "24 16 * * TUE"])).unwrap();
        let reordered: Schedules =
            serde_json::from_value(json!(["24 16 * * TUE", "0 14 * * MON"])).unwrap();
        let local = FixedOffset::east_opt(8 * 3600).unwrap();
        let moment = |day, hour, minute| {
            local
                .with_ymd_and_hms(2026, 12, day, hour, minute, 0)
                .unwrap()
        };
        let monday = schedules.period_at(&moment(7, 14, 2)).unwrap();
        let tuesday = schedules.period_at(&moment(8, 16, 24)).unwrap();
        let wednesday = reordered.period_at(&moment(9, 9, 0)).unwrap();
        assert_eq!(monday.boundary, moment(7, 14, 0).timestamp());
        assert_eq!(tuesday.boundary, moment(8, 16, 24).timestamp());
        assert!(tuesday.elapsed_since(&monday));
        assert!(!wednesday.should_replace(&tuesday));
    }
}

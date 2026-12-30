use chrono::{DateTime, Duration, Local, NaiveDateTime, TimeZone};

use crate::SnoozeTime;

pub(crate) const FOLDER: &str = "GRAPEMAIL_SNOOZED";
pub(crate) const PRESETS: [(SnoozeTime, &str); 6] = [
    (SnoozeTime::FiveMinutes, "5 min"),
    (SnoozeTime::FifteenMinutes, "15 min"),
    (SnoozeTime::ThirtyMinutes, "30 min"),
    (SnoozeTime::OneHour, "1 hour"),
    (SnoozeTime::TwoHours, "2 hours"),
    (SnoozeTime::Tomorrow, "Tomorrow at 9:00 a.m."),
];
pub(crate) const INPUT_FORMAT: &str = "%Y-%m-%d %H:%M";

pub(crate) fn deadline(
    choice: SnoozeTime,
    custom: &str,
    now: DateTime<Local>,
) -> Result<i64, &'static str> {
    let minutes = match choice {
        SnoozeTime::FiveMinutes => 5,
        SnoozeTime::FifteenMinutes => 15,
        SnoozeTime::ThirtyMinutes => 30,
        SnoozeTime::OneHour => 60,
        SnoozeTime::TwoHours => 120,
        SnoozeTime::Tomorrow | SnoozeTime::Custom => {
            let local = if choice == SnoozeTime::Tomorrow {
                now.date_naive()
                    .succ_opt()
                    .and_then(|day| day.and_hms_opt(9, 0, 0))
            } else {
                NaiveDateTime::parse_from_str(custom, INPUT_FORMAT).ok()
            }
            .ok_or("Enter a date as YYYY-MM-DD and a time as HH:MM.")?;
            let resolved = Local.from_local_datetime(&local);
            let target = resolved
                .earliest()
                .filter(|target| *target > now)
                .or_else(|| resolved.latest().filter(|target| *target > now));
            return target
                .map(|target| target.timestamp_millis())
                .ok_or("Choose a valid local date and time in the future.");
        }
    };
    Ok((now + Duration::minutes(minutes)).timestamp_millis())
}

pub(crate) fn local_time(epoch_ms: i64, format: &str) -> String {
    DateTime::from_timestamp_millis(epoch_ms)
        .map(|time| time.with_timezone(&Local).format(format).to_string())
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn supports_relative_tomorrow_and_valid_custom_deadlines() {
        let now = Local::now();
        assert_eq!(
            deadline(SnoozeTime::FiveMinutes, "", now),
            Ok((now + Duration::minutes(5)).timestamp_millis())
        );
        assert_eq!(
            deadline(SnoozeTime::TwoHours, "", now),
            Ok((now + Duration::hours(2)).timestamp_millis())
        );
        let tomorrow = deadline(SnoozeTime::Tomorrow, "", now).unwrap();
        assert_eq!(
            local_time(tomorrow, INPUT_FORMAT),
            format!("{} 09:00", now.date_naive().succ_opt().unwrap())
        );
        let custom = (now + Duration::days(2)).format(INPUT_FORMAT).to_string();
        assert_eq!(
            local_time(
                deadline(SnoozeTime::Custom, &custom, now).unwrap(),
                INPUT_FORMAT
            ),
            custom
        );
        assert!(deadline(SnoozeTime::Custom, "bad", now).is_err());
        assert!(deadline(SnoozeTime::Custom, "2000-01-01 09:00", now).is_err());
    }
}

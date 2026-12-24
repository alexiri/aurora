//! The one cron parser of the product: schedules (the API) and template automations accept the
//! same expressions and fire them at the same times (`10 §Schedules`).

use croner::Cron;
use croner::errors::CronError;
use croner::parser::CronParser;

/// Parse a 5-field expression (the caller has checked the field count).
pub fn parse(expr: &str) -> Result<Cron, CronError> {
    // The step shorthand `5/5` (= `5-59/5`) is accepted: saved schedules use it.
    let parser = CronParser::builder().sloppy_ranges(true).build();
    let (text, never) = as_saved(expr)?;
    let cron = parser.parse(&text)?;
    if !never {
        return Ok(cron);
    }
    // Every other field has just been checked; 30 February never comes.
    let mut fields: Vec<&str> = text.split_whitespace().collect();
    if let [_, _, day, month, weekday] = fields.as_mut_slice() {
        (*day, *month, *weekday) = ("30", "2", "*");
    }
    parser.parse(&fields.join(" "))
}

/// Names in the order they are replaced: weekdays first (`-SUN` ends a range, so it is 7), then
/// months.
const NAMES: [(&str, &str); 20] = [
    ("-SUN", "-7"),
    ("SUN", "0"),
    ("MON", "1"),
    ("TUE", "2"),
    ("WED", "3"),
    ("THU", "4"),
    ("FRI", "5"),
    ("SAT", "6"),
    ("JAN", "1"),
    ("FEB", "2"),
    ("MAR", "3"),
    ("APR", "4"),
    ("MAY", "5"),
    ("JUN", "6"),
    ("JUL", "7"),
    ("AUG", "8"),
    ("SEP", "9"),
    ("OCT", "10"),
    ("NOV", "11"),
    ("DEC", "12"),
];

/// The expression as `croner` before 5 read it, spelled so that today's `croner` reads it the same
/// way: saved schedules and templates keep their meaning, and the same expressions are accepted.
///
/// - Every name is replaced by its number in whichever field it stands (5 refuses a name outside
///   its own field), which also keeps `SUN-SUN` as `0-7`, the whole week (5 reads Sunday only).
/// - A bare `L` among the weekdays matches no weekday (5 refuses it), and an empty list entry
///   (`5,`) matches nothing (5.0.2 refuses it): both are dropped.
/// - In the day of the month, what follows a `W` is dropped (`15W5` is `15W`; 5.1 refuses it), and
///   `LW` beside `L` is `LW` alone (5.0.2 reads both).
/// - A weekday that ends in `L` is the last one of the month whatever stands between (`5#2L` is
///   `5L`; 5.1.2 refuses it).
/// - `*` or `?` as one entry of a list is refused (5.0.2 accepts it).
///
/// The second value is true when nothing can ever match; every field then still holds what is to
/// be checked.
fn as_saved(expr: &str) -> Result<(String, bool), CronError> {
    let mut text = expr.to_uppercase();
    for (name, number) in NAMES {
        text = text.replace(name, number);
    }
    let mut fields: Vec<String> = text.split_whitespace().map(str::to_owned).collect();
    let [minute, hour, day, month, weekday] = fields.as_mut_slice() else {
        return Ok((fields.join(" "), false));
    };
    let mut never = false;
    for field in [minute, hour, month] {
        *field = listed(field, |item| Some(item.to_owned()))?.unwrap_or_else(|| {
            never = true;
            "*".to_owned()
        });
    }

    let last_weekday = day.split(',').any(|item| item.starts_with("LW"));
    let days = listed(day, |item| match item.split_once('W') {
        Some((date, _)) => Some(format!("{date}W")),
        None if item == "L" && last_weekday => None,
        None => Some(item.to_owned()),
    })?;
    let (and, list) = match weekday.strip_prefix('+') {
        Some(list) => ("+", list),
        None => ("", weekday.as_str()),
    };
    let weekdays = listed(list, |item| (item != "L").then(|| last_of_month(item)))?;
    // Without `+` a day matches by its date or by its weekday when both are given, so a list that
    // came out empty leaves the other one to decide; an open other one (`*`) does not.
    let open = |list: &Option<String>| matches!(list.as_deref(), Some("*" | "?"));
    never |= match (&days, &weekdays) {
        (Some(_), Some(_)) => false,
        (None, None) => true,
        (None, other) | (other, None) => !and.is_empty() || open(other),
    };
    *day = days.unwrap_or_else(|| "*".to_owned());
    *weekday = weekdays.map_or_else(|| "*".to_owned(), |list| format!("{and}{list}"));
    Ok((fields.join(" "), never))
}

/// A weekday entry that ends in `L`, without what stands between the weekday and that `L`.
fn last_of_month(item: &str) -> String {
    let weekday = match item.split_once('#') {
        Some((weekday, _)) => weekday,
        // Without `#` only a single weekday takes an `L`, not a range or a step.
        None if item.contains(['-', '/']) => return item.to_owned(),
        None => item.split('L').next().unwrap_or_default(),
    };
    if item.ends_with('L') && !weekday.is_empty() {
        format!("{weekday}#L")
    } else {
        item.to_owned()
    }
}

/// The list with each entry as `read` gives it, without the empty ones; `None` when none is left.
fn listed(field: &str, read: impl Fn(&str) -> Option<String>) -> Result<Option<String>, CronError> {
    if field.contains(',') && field.split(',').any(|item| matches!(item, "*" | "?")) {
        return Err(CronError::ComponentError(
            "`*` can't be one entry of a list.".to_owned(),
        ));
    }
    let kept: Vec<String> = field
        .split(',')
        .filter(|item| !item.is_empty())
        .filter_map(read)
        .collect();
    Ok((!kept.is_empty()).then(|| kept.join(",")))
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use chrono::{DateTime, Utc};

    fn at(s: &str) -> DateTime<Utc> {
        s.parse().unwrap()
    }

    /// The first `n` fire times after Friday 2026-12-04 12:00:30 UTC; empty when the expression
    /// is refused or never fires.
    fn fires(expr: &str, n: usize) -> Vec<DateTime<Utc>> {
        let Ok(cron) = parse(expr) else {
            return Vec::new();
        };
        let mut prev = at("2026-12-04T12:00:30Z");
        let mut out = Vec::new();
        while out.len() < n {
            let Ok(next) = cron.find_next_occurrence(&prev, false) else {
                break;
            };
            out.push(next);
            prev = next;
        }
        out
    }

    fn days(expr: &str, expected: &[&str]) {
        let want: Vec<_> = expected
            .iter()
            .map(|d| at(&format!("{d}T00:00:00Z")))
            .collect();
        assert_eq!(fires(expr, want.len()), want, "{expr}");
    }

    /// A weekday or month name outside its own field is read as its number (weekdays first, so a
    /// month name in the weekday field is a weekday number). Saved schedules may rely on it.
    #[test]
    fn a_name_outside_its_field_reads_as_its_number() {
        // JAN = 1, a Monday.
        days("0 0 * * jan", &["2026-12-07", "2026-12-14"]);
        days("0 0 * * MAR-MAY", &["2026-12-09", "2026-12-10"]);
        // MON = 1: January, and the first of the month.
        days("0 0 1 mon *", &["2027-01-01", "2028-01-01"]);
        days("0 0 mon * *", &["2027-01-01", "2027-02-01"]);
        assert_eq!(
            fires("mon * * * *", 2),
            vec![at("2026-12-04T12:01:00Z"), at("2026-12-04T13:01:00Z")]
        );
        assert_eq!(fires("0 tue * * *", 1), vec![at("2026-12-05T02:00:00Z")]);
        // SUN = 0 is no month and no day of the month.
        assert!(parse("0 0 * sun *").is_err());
        assert!(parse("0 0 sun * *").is_err());
    }

    /// A bare `L` among the weekdays matches no weekday and is otherwise ignored.
    #[test]
    fn a_bare_l_weekday_is_ignored() {
        days("0 0 * * 1,L", &["2026-12-07", "2026-12-14"]);
        days("0 0 * * l,MON", &["2026-12-07", "2026-12-14"]);
        // Day of month OR no weekday: the day of month.
        days("0 0 15 * L", &["2026-12-15", "2027-01-15"]);
        days("0 0 15 * L,L", &["2026-12-15", "2027-01-15"]);
        days("0 0 15 * +1,L", &["2027-02-15", "2027-03-15"]);
        // Nothing left that could match: it parses and never fires, which is what a template and a
        // schedule are told.
        for never in ["0 0 * * L", "0 0 ? * L,L", "0 0 15 * +L"] {
            assert!(parse(never).is_ok(), "{never}");
            assert!(fires(never, 1).is_empty(), "{never}");
        }
        // The other fields are still checked.
        for refused in ["60 0 * * L", "0 0 * 13 L", "0 0 32 * +L", "0 0 * * *,L"] {
            assert!(parse(refused).is_err(), "{refused}");
        }
    }

    /// An empty entry of a list matches nothing and is otherwise ignored (`croner` 5.0.2 refuses it).
    #[test]
    fn an_empty_list_entry_is_ignored() {
        days("0 0 15, * *", &["2026-12-15", "2027-01-15"]);
        days("0 0 , * 1", &["2026-12-07", "2026-12-14"]);
        days("0 0 * 1,,2 MON,", &["2027-01-04", "2027-01-11"]);
        for never in [
            "0 , * * *",
            ", 0 * * 1",
            "0 0 * , 1",
            "0 0 , * *",
            "0 0 1 * +",
        ] {
            assert!(parse(never).is_ok(), "{never}");
            assert!(fires(never, 1).is_empty(), "{never}");
        }
        for refused in ["0 0 *,5 * *", "*,5 0 * * *", "0 0 * * ?,1", "0 0 32, * *"] {
            assert!(parse(refused).is_err(), "{refused}");
        }
    }

    /// Text around `L` and `W` that `croner` 5.1 refuses, and `L` beside `LW`.
    #[test]
    fn text_around_l_and_w_is_ignored() {
        days("0 0 5W5 * *", &["2027-01-05", "2027-02-05"]);
        for last_friday in ["0 0 * * 5#2L", "0 0 * * 5LL", "0 0 * * fri#2l"] {
            days(last_friday, &["2026-12-25", "2027-01-29"]);
        }
        // January 2027 ends on a Sunday: only its last working day counts.
        days("0 0 L,LW * *", &["2026-12-31", "2027-01-29", "2027-02-26"]);
        for refused in ["0 0 * * 1-5L", "0 0 * * 5L#L", "0 0 * * 9LL"] {
            assert!(parse(refused).is_err(), "{refused}");
        }
    }

    /// `SUN-SUN` is the whole week (`0-7`).
    #[test]
    fn sun_to_sun_is_every_day() {
        days(
            "0 0 * * SUN-SUN",
            &["2026-12-05", "2026-12-06", "2026-12-07"],
        );
        days(
            "0 0 * * sun-sun/2",
            &["2026-12-05", "2026-12-06", "2026-12-08"],
        );
    }

    #[test]
    fn the_usual_forms_keep_their_meaning() {
        days("0 0 * * 5L", &["2026-12-25", "2027-01-29"]);
        days("0 0 * * 1#2", &["2026-12-14", "2027-01-11"]);
        days("0 0 L * *", &["2026-12-31", "2027-01-31"]);
        days("0 0 5W * *", &["2027-01-05", "2027-02-05"]);
        days("0 0 * * 7", &["2026-12-06", "2026-12-13"]);
        days("0 0 * jan-mar mon-fri", &["2027-01-01", "2027-01-04"]);
        days(
            "0 0 * * SAT-SUN",
            &["2026-12-05", "2026-12-06", "2026-12-12"],
        );
        assert_eq!(fires("5/5 * * * *", 1), vec![at("2026-12-04T12:05:00Z")]);
        for refused in [
            "0 0 * * 8",
            "60 * * * *",
            "0 0 * * funday",
            "@daily x x x x",
        ] {
            assert!(parse(refused).is_err(), "{refused}");
        }
    }
}

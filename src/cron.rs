//! Standard cron expressions: minute, hour, day of the month, month, day of the week.

use std::mem;

use crate::schedule::{DAYS, MONTHS, clock, local};

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Cron {
    /// One bit for each value.
    minutes: u64,
    hours: u64,
    days: u64,
    months: u64,
    /// Sunday is the lowest.
    weekdays: u64,
    /// When neither starts with a star, cron wants either of them to match, not both.
    either: bool,
}

struct Field {
    name: &'static str,
    low: u32,
    high: u32,
    names: &'static [&'static str],
}

const MONTH_NAMES: [&str; 12] =
    ["jan", "feb", "mar", "apr", "may", "jun", "jul", "aug", "sep", "oct", "nov", "dec"];
const WEEKDAY_NAMES: [&str; 7] = ["sun", "mon", "tue", "wed", "thu", "fri", "sat"];
const FIELDS: [Field; 5] = [
    Field { name: "Minutes", low: 0, high: 59, names: &[] },
    Field { name: "Hours", low: 0, high: 23, names: &[] },
    Field { name: "Days", low: 1, high: 31, names: &[] },
    Field { name: "Months", low: 1, high: 12, names: &MONTH_NAMES },
    // Seven is Sunday too.
    Field { name: "Days of the week", low: 0, high: 7, names: &WEEKDAY_NAMES },
];
const ORDER: &str = "minute, hour, day, month, day of the week";

impl Field {
    fn value(&self, text: &str) -> Result<u32, String> {
        if let Some(at) = self.names.iter().position(|n| *n == text) {
            return Ok(at as u32 + self.low);
        }
        let digits = !text.is_empty() && text.bytes().all(|b| b.is_ascii_digit());
        let number = text.parse().ok().filter(|_| digits);
        let Some(number) = number else {
            return Err(format!("{}: “{text}” is not valid", self.name));
        };
        if (self.low..=self.high).contains(&number) {
            Ok(number)
        } else {
            Err(format!("{} go from {} to {}", self.name, self.low, self.high))
        }
    }

    fn parse(&self, text: &str) -> Result<u64, String> {
        let mut out = 0;
        for part in text.split(',') {
            let (range, step) = match part.split_once('/') {
                Some((range, step)) => {
                    let number = step.parse().ok().filter(|s: &u32| (1..=self.high).contains(s));
                    let step = number
                        .ok_or_else(|| format!("{}: “/{step}” is not a valid step", self.name))?;
                    (range, Some(step))
                }
                None => (part, None),
            };
            let (from, to) = if range == "*" {
                (self.low, self.high)
            } else if let Some((from, to)) = range.split_once('-') {
                let (from, mut to) = (self.value(from)?, self.value(to)?);
                // So that sat-sun works.
                if to == 0 && self.high == 7 && from > 0 {
                    to = 7;
                }
                if from > to {
                    return Err(format!("{}: “{range}” goes backwards", self.name));
                }
                (from, to)
            } else {
                let from = self.value(range)?;
                (from, if step.is_some() { self.high } else { from })
            };
            for value in (from..=to).step_by(step.unwrap_or(1) as usize) {
                out |= 1 << value;
            }
        }
        Ok(out)
    }
}

fn has(set: u64, value: u32) -> bool {
    set >> value & 1 == 1
}

fn all(low: u32, high: u32) -> u64 {
    (low..=high).fold(0, |set, v| set | 1 << v)
}

fn values(set: u64) -> Vec<u32> {
    (0..64).filter(|v| has(set, *v)).collect()
}

fn days_in(month: u32, year: i32) -> u32 {
    match month {
        4 | 6 | 9 | 11 => 30,
        2 if year % 4 == 0 && (year % 100 != 0 || year % 400 == 0) => 29,
        2 => 28,
        _ => 31,
    }
}

impl Cron {
    /// The error is for the user.
    pub fn parse(text: &str) -> Result<Self, String> {
        let text = text.trim().to_lowercase();
        let text = match text.as_str() {
            "@yearly" | "@annually" => "0 0 1 1 *",
            "@monthly" => "0 0 1 * *",
            "@weekly" => "0 0 * * 0",
            "@daily" | "@midnight" => "0 0 * * *",
            "@hourly" => "0 * * * *",
            "@reboot" => return Err("For that there is “Start at login”".into()),
            text => text,
        };
        let parts: Vec<_> = text.split_whitespace().collect();
        if parts.len() < 5 {
            // What is there may be wrong already.
            for (field, part) in FIELDS.iter().zip(&parts) {
                field.parse(part)?;
            }
            return Err(format!("It takes 5 fields: {ORDER}"));
        }
        if parts.len() > 5 {
            return Err(format!("Only 5 fields, without the command: {ORDER}"));
        }
        let mut sets = [0; 5];
        for ((set, field), part) in sets.iter_mut().zip(&FIELDS).zip(&parts) {
            *set = field.parse(part)?;
        }
        let [minutes, hours, days, months, mut weekdays] = sets;
        weekdays = (weekdays | weekdays >> 7) & all(0, 6);
        let either = !parts[2].starts_with('*') && !parts[4].starts_with('*');
        let exists = values(months).iter().any(|m| days & all(1, days_in(*m, 2000)) != 0);
        if !exists && !either {
            return Err("There is no such day in those months".into());
        }
        Ok(Self { minutes, hours, days, months, weekdays, either })
    }

    fn matches_day(&self, day: u32, weekday: u32) -> bool {
        let (day, weekday) = (has(self.days, day), has(self.weekdays, weekday));
        if self.either { day || weekday } else { day && weekday }
    }

    /// First time after the last one, in seconds since 1970.
    pub fn next(&self, last: i64) -> Option<i64> {
        // At any hour: follow real time, so that nothing changes when the clocks do.
        if self.hours == all(0, 23) {
            let first = last - last.rem_euclid(60) + 60;
            let found = (0..180).map(|m| first + m * 60).find(|at| {
                let t = local(*at);
                has(self.minutes, t.tm_min as u32)
                    && has(self.months, t.tm_mon as u32 + 1)
                    && self.matches_day(t.tm_mday as u32, t.tm_wday as u32)
            });
            if found.is_some() {
                return found;
            }
        }
        let start = local(last);
        let (mut year, mut month) = (start.tm_year + 1900, start.tm_mon as u32 + 1);
        let (mut day, mut weekday) = (start.tm_mday as u32, start.tm_wday as u32);
        // 29 February may be eight years away, and more on a given day of the week.
        for _ in 0..366 * 41 {
            if has(self.months, month) && self.matches_day(day, weekday) {
                let times = values(self.hours).into_iter().flat_map(|h| {
                    values(self.minutes).into_iter().map(move |m| (h, m))
                });
                let at = times.map(|(h, m)| moment_of(year, month, day, h, m)).find(|t| *t > last);
                if at.is_some() {
                    return at;
                }
            }
            weekday = (weekday + 1) % 7;
            day += 1;
            if day > days_in(month, year) {
                (day, month) = (1, month + 1);
                if month > 12 {
                    (month, year) = (1, year + 1);
                }
            }
        }
        None
    }

    /// In words, unless it would take too many.
    pub fn describe(&self) -> Option<String> {
        let (time, interval) = self.describe_time()?;
        let mut parts = vec![time];
        let any_day = self.days == all(1, 31);
        let any_weekday = self.weekdays == all(0, 6);
        let month_days = || {
            let days: Vec<_> = values(self.days).iter().map(u32::to_string).collect();
            let word = if days.len() == 1 { "day" } else { "days" };
            (days.len() <= 4).then(|| format!("on {word} {} of the month", list(&days, "and")))
        };
        match (any_day, any_weekday) {
            _ if self.either && (any_day || any_weekday) => parts.push("every day".into()),
            (true, true) if interval => (),
            (true, true) => parts.push("every day".into()),
            (true, false) => parts.push(self.describe_weekdays()),
            (false, true) => parts.push(month_days()?),
            (false, false) => {
                let word = if self.either { "or on" } else { "only if" };
                parts.push(format!("{} {word} {}", month_days()?, self.describe_weekdays()));
            }
        }
        if self.months != all(1, 12) {
            let months: Vec<_> =
                values(self.months).iter().map(|m| MONTHS[*m as usize - 1].to_owned()).collect();
            if months.len() > 6 {
                return None;
            }
            parts.push(format!("in {}", list(&months, "and")));
        }
        Some(parts.join(", "))
    }

    /// Also whether it goes on through the day.
    fn describe_time(&self) -> Option<(String, bool)> {
        let (minutes, hours) = (values(self.minutes), values(self.hours));
        let time = |hour: u32, minute: u32| clock((hour * 60 + minute) as u16);
        let any_hour = hours.len() == 24;
        let row = hours.windows(2).all(|w| w[1] == w[0] + 1);
        let (first, last) = (hours[0], hours[hours.len() - 1]);
        if let [minute] = minutes[..] {
            let past = if minute == 0 { String::new() } else { format!(" at :{minute:02}") };
            if any_hour {
                return Some((format!("Every hour{past}"), true));
            }
            if hours.len() <= 3 {
                let times: Vec<_> = hours.iter().map(|h| time(*h, minute)).collect();
                return Some((format!("At {}", list(&times, "and")), false));
            }
            if let Some(step) = step(self.hours, 24) {
                return Some((format!("Every {step} hours{past}"), true));
            }
            let range = format!("Every hour, {} to {}", time(first, minute), time(last, minute));
            return row.then_some((range, true));
        }
        let every = match step(self.minutes, 60)? {
            1 => "Every minute".to_owned(),
            step => format!("Every {step} minutes"),
        };
        if any_hour {
            return Some((every, true));
        }
        let end = time(last, *minutes.last()?);
        row.then(|| (format!("{every}, {} to {end}", time(first, 0)), true))
    }

    fn describe_weekdays(&self) -> String {
        // Monday first.
        let days: Vec<_> = (0..7).filter(|d| has(self.weekdays, (d + 1) % 7)).collect();
        if days == [0, 1, 2, 3, 4] {
            return "Monday to Friday".into();
        }
        let names: Vec<_> = days.iter().map(|d| DAYS[*d as usize].to_owned()).collect();
        list(&names, "and")
    }
}

/// The step, when the values are its multiples and it fits evenly.
fn step(set: u64, size: u32) -> Option<u32> {
    let step = values(set).get(1).copied()?;
    let even = (0..size).step_by(step as usize).fold(0u64, |s, v| s | 1 << v);
    (values(set)[0] == 0 && size.is_multiple_of(step) && set == even).then_some(step)
}

fn list(items: &[String], word: &str) -> String {
    match items {
        [rest @ .., last] if !rest.is_empty() => format!("{} {word} {last}", rest.join(", ")),
        _ => items.concat(),
    }
}

/// Times skipped when clocks go forward become the closest that exist.
fn moment_of(year: i32, month: u32, day: u32, hour: u32, minute: u32) -> i64 {
    let mut time: libc::tm = unsafe { mem::zeroed() };
    time.tm_year = year - 1900;
    time.tm_mon = month as i32 - 1;
    time.tm_mday = day as i32;
    time.tm_hour = hour as i32;
    time.tm_min = minute as i32;
    time.tm_isdst = -1;
    unsafe { libc::mktime(&mut time) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn descriptions() {
        for (text, words) in [
            ("*/15 9-18 * * mon-fri", "Every 15 minutes, 09:00 to 18:45, Monday to Friday"),
            ("0 9 * * *", "At 09:00, every day"),
            ("30 8,18 * * 6,7", "At 08:30 and 18:30, Sat and Sun"),
            ("0 0 1 * *", "At 00:00, on day 1 of the month"),
            ("0 0 1 */3 *", "At 00:00, on day 1 of the month, in Jan, Apr, Jul and Oct"),
            ("5 * * * *", "Every hour at :05"),
            ("0 */2 * * *", "Every 2 hours"),
            ("0 9-17 * * 1-5", "Every hour, 09:00 to 17:00, Monday to Friday"),
            ("* * * * *", "Every minute"),
            ("0 3 1,15 * fri", "At 03:00, on days 1 and 15 of the month or on Fri"),
            ("@weekly", "At 00:00, Sun"),
            ("0 0 * * SAT-SUN", "At 00:00, Sat and Sun"),
        ] {
            assert_eq!(Cron::parse(text).unwrap().describe().as_deref(), Some(words), "{text}");
        }
        for text in ["*/7 * * * *", "1,2,40 * * * *", "0 0 */2 * *", "0 1,5,6,9 * * *"] {
            assert_eq!(Cron::parse(text).unwrap().describe(), None, "{text}");
        }
    }

    #[test]
    fn errors_say_what_is_wrong() {
        for (text, part) in [
            ("", "5 fields"),
            ("0 9 *", "5 fields"),
            ("0 24", "Hours go from 0 to 23"),
            ("60 * * * *", "Minutes go from 0 to 59"),
            ("0 0 0 * *", "Days go from 1 to 31"),
            ("0 0 * * 8", "Days of the week go from 0 to 7"),
            ("*/0 * * * *", "step"),
            ("0 0 * * fri-mon", "backwards"),
            ("0 0 * foo *", "“foo”"),
            ("0 0 +1 * *", "“+1”"),
            ("0 0 30 2 *", "no such day"),
            ("0 9 * * * backup.sh", "without the command"),
            ("@reboot", "Start at login"),
            ("1,,2 * * * *", "not valid"),
        ] {
            let error = Cron::parse(text).expect_err(text);
            assert!(error.contains(part), "{text}: {error}");
        }
    }
}

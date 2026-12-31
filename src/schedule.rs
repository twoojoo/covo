//! When saved commands start by themselves.

use std::collections::HashMap;
use std::io::{self, Write};
use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};
use std::{fs, mem};

use serde::{Deserialize, Serialize};

use crate::cron::Cron;
use crate::saved::data_dir;

pub const DAYS: [&str; 7] = ["Mon", "Tue", "Wed", "Thu", "Fri", "Sat", "Sun"];
pub const MONTHS: [&str; 12] =
    ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"];
pub const EVERY_DAY: u8 = 0b111_1111;
const WEEKDAYS: u8 = 0b001_1111;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum Schedule {
    Every { minutes: u32 },
    /// Local time, as minutes since midnight. The lowest bit of `days` is Monday.
    At { minute: u16, days: u8 },
    Cron { expression: String },
}

impl Schedule {
    /// The first time it is due after the last one, both as seconds since 1970.
    pub fn next(&self, last: i64) -> Option<i64> {
        match *self {
            Self::Cron { ref expression } => Cron::parse(expression).ok()?.next(last),
            Self::Every { minutes } => (minutes > 0).then(|| last + i64::from(minutes) * 60),
            Self::At { minute, days } => {
                let start = local(last);
                // The same day of next week too, if its time today is past.
                (0..=7).find_map(|ahead| {
                    let mut day: libc::tm = unsafe { mem::zeroed() };
                    day.tm_year = start.tm_year;
                    day.tm_mon = start.tm_mon;
                    day.tm_mday = start.tm_mday + ahead;
                    day.tm_hour = i32::from(minute / 60);
                    day.tm_min = i32::from(minute % 60);
                    // Let the system find out about daylight saving time.
                    day.tm_isdst = -1;
                    let at = unsafe { libc::mktime(&mut day) };
                    let monday_first = (start.tm_wday + 6 + ahead) % 7;
                    (days >> monday_first & 1 == 1 && at > last).then_some(at)
                })
            }
        }
    }

    pub fn describe(&self) -> String {
        match *self {
            Self::Cron { ref expression } => Cron::parse(expression)
                .ok()
                .and_then(|c| c.describe())
                .unwrap_or_else(|| format!("Cron {expression}")),
            Self::Every { minutes } => format!("Every {}", interval(minutes)),
            Self::At { minute, days } => {
                let days = match days & EVERY_DAY {
                    EVERY_DAY => "Every day".to_owned(),
                    WEEKDAYS => "Monday to Friday".to_owned(),
                    days => {
                        let on = DAYS.iter().enumerate().filter(|(i, _)| days >> i & 1 == 1);
                        on.map(|(_, name)| *name).collect::<Vec<_>>().join(", ")
                    }
                };
                format!("{days} at {}", clock(minute))
            }
        }
    }

    /// The same as a cron expression, when there is one.
    pub fn to_cron(&self) -> Option<String> {
        match *self {
            Self::Cron { ref expression } => Some(expression.clone()),
            Self::Every { minutes: 1 } => Some("* * * * *".into()),
            Self::Every { minutes: 60 } => Some("0 * * * *".into()),
            Self::Every { minutes: 1440 } => Some("0 0 * * *".into()),
            Self::Every { minutes: m @ 1..60 } if 60 % m == 0 => Some(format!("*/{m} * * * *")),
            Self::Every { minutes: m } if m > 0 && m % 60 == 0 && 1440 % m == 0 => {
                Some(format!("0 */{} * * *", m / 60))
            }
            Self::Every { .. } => None,
            Self::At { minute, days } => {
                let days = match days & EVERY_DAY {
                    0 => return None,
                    EVERY_DAY => "*".to_owned(),
                    WEEKDAYS => "mon-fri".to_owned(),
                    days => {
                        let on = DAYS.iter().enumerate().filter(|(i, _)| days >> i & 1 == 1);
                        on.map(|(_, name)| name.to_lowercase()).collect::<Vec<_>>().join(",")
                    }
                };
                Some(format!("{} {} * * {days}", minute % 60, minute / 60))
            }
        }
    }
}

pub fn interval(minutes: u32) -> String {
    match (minutes / 60, minutes % 60) {
        (0, m) => format!("{m} minutes"),
        (1, 0) => "hour".into(),
        (h, 0) => format!("{h} hours"),
        (h, m) => format!("{h} h {m} min"),
    }
}

pub fn clock(minute: u16) -> String {
    format!("{:02}:{:02}", minute / 60, minute % 60)
}

/// Read a time of the day, such as 9:30 or 9.
pub fn parse_clock(text: &str) -> Option<u16> {
    let (hours, minutes) = text.trim().split_once([':', '.']).unwrap_or((text.trim(), "00"));
    let number = |text: &str, digits: usize| -> Option<u16> {
        let good = (digits..=2).contains(&text.len()) && text.bytes().all(|b| b.is_ascii_digit());
        good.then(|| text.parse().ok()).flatten()
    };
    let (hours, minutes) = (number(hours, 1)?, number(minutes, 2)?);
    (hours < 24 && minutes < 60).then_some(hours * 60 + minutes)
}

/// When something is due, short: within a week the day is enough.
pub fn moment(at: i64, now: i64) -> String {
    let far = at - now > 6 * 86400;
    let (at, now) = (local(at), local(now));
    let time = format!("{:02}:{:02}", at.tm_hour, at.tm_min);
    if (at.tm_year, at.tm_yday) == (now.tm_year, now.tm_yday) {
        time
    } else if far {
        let day = format!("{} {}", at.tm_mday, MONTHS[at.tm_mon as usize]);
        if at.tm_year == now.tm_year || at.tm_year == now.tm_year + 1 && at.tm_mon < now.tm_mon {
            format!("{day} {time}")
        } else {
            format!("{day} {} {time}", at.tm_year + 1900)
        }
    } else {
        format!("{} {time}", DAYS[(at.tm_wday as usize + 6) % 7])
    }
}

/// When something happened, for reading.
pub fn past(at: i64, now: i64) -> String {
    let (day, today) = (local(at), local(now));
    let yesterday = local(now - i64::from(today.tm_hour + 12) * 3600);
    let same = |other: &libc::tm| (day.tm_year, day.tm_yday) == (other.tm_year, other.tm_yday);
    let time = format!("{:02}:{:02}", day.tm_hour, day.tm_min);
    if same(&today) {
        return time;
    }
    if same(&yesterday) {
        return format!("Yesterday {time}");
    }
    let name = DAYS[(day.tm_wday as usize + 6) % 7];
    format!("{name} {} {} {time}", day.tm_mday, MONTHS[day.tm_mon as usize])
}

pub fn now() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs() as i64)
}

pub(crate) fn local(time: i64) -> libc::tm {
    unsafe extern "C" {
        fn tzset();
    }
    unsafe {
        // The user may have moved to another time zone.
        tzset();
        let mut out = mem::zeroed();
        libc::localtime_r(&time, &mut out);
        out
    }
}

/// When each scheduled command last started, or got its schedule.
#[derive(Default)]
pub struct Runs {
    path: PathBuf,
    last: HashMap<u64, i64>,
}

impl Runs {
    pub fn default_path() -> PathBuf {
        data_dir().join("runs.json")
    }

    /// Losing them only means waiting for the next time.
    pub fn load(path: PathBuf) -> Self {
        let last = fs::read(&path).ok().and_then(|b| serde_json::from_slice(&b).ok());
        Self { path, last: last.unwrap_or_default() }
    }

    pub fn get(&self, command: u64) -> Option<i64> {
        self.last.get(&command).copied()
    }

    pub fn set(&mut self, command: u64, at: Option<i64>) -> io::Result<()> {
        let before = match at {
            Some(at) => self.last.insert(command, at),
            None => self.last.remove(&command),
        };
        if before == at {
            return Ok(());
        }
        if let Some(dir) = self.path.parent() {
            fs::create_dir_all(dir)?;
        }
        let new = self.path.with_extension("json.new");
        fs::File::create(&new)?.write_all(&serde_json::to_vec(&self.last)?)?;
        fs::rename(new, &self.path)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The only test that depends on the time zone, so that it can choose it.
    #[test]
    fn due() {
        unsafe { std::env::set_var("TZ", "Europe/Rome") };
        // Thursday 31 December 2026, 08:00 in Rome.
        let now = 1_798_700_400;
        assert_eq!(moment(now, now), "08:00");
        assert_eq!(past(now - 3600, now), "07:00");
        assert_eq!(past(now - 9 * 3600, now), "Yesterday 23:00");
        assert_eq!(past(now - 33 * 3600, now), "Tue 29 Dec 23:00");
        let at = |minute, days| Schedule::At { minute, days };
        let next = |s: Schedule, last| moment(s.next(last).unwrap(), last);

        assert_eq!(next(at(9 * 60, EVERY_DAY), now), "09:00");
        assert_eq!(next(at(7 * 60, EVERY_DAY), now), "Fri 07:00");
        // Exactly now counts as done.
        assert_eq!(next(at(8 * 60, EVERY_DAY), now), "Fri 08:00");
        assert_eq!(next(at(7 * 60 + 30, 1), now), "Mon 07:30");
        // Only on Thursdays, and today's time is past.
        let thursday = at(7 * 60, 0b1000);
        assert_eq!(thursday.next(now), Some(now - 3600 + 7 * 86400));
        assert_eq!(at(60, 0).next(now), None);
        assert_eq!(Schedule::Every { minutes: 30 }.next(now), Some(now + 1800));
        assert_eq!(Schedule::Every { minutes: 0 }.next(now), None);

        // Clocks go forward on 28 March 2027 and back on 31 October.
        for day in [1_806_130_800, 1_824_876_000] {
            let nine = at(9 * 60, EVERY_DAY);
            assert_eq!(moment(day, day), "08:00", "{day}");
            assert_eq!(next(nine.clone(), day), "09:00");
            let first = nine.next(day).unwrap();
            assert_eq!(moment(nine.next(first).unwrap(), nine.next(first).unwrap()), "09:00");
            assert_ne!(nine.next(first).unwrap() - first, 0);
        }
        let cron = |text: &str| Schedule::Cron { expression: text.into() };
        let few = |text: &str, from: i64| {
            let mut last = from;
            let times = (0..3).map(|_| {
                last = cron(text).next(last).unwrap();
                moment(last, from)
            });
            times.collect::<Vec<_>>().join(" ")
        };
        assert_eq!(few("*/15 9-18 * * mon-fri", now), "09:00 09:15 09:30");
        assert_eq!(few("0,30 8 * * 1-5", now), "08:30 Fri 08:00 Fri 08:30");
        assert_eq!(few("0 0 1 * *", now), "Fri 00:00 1 Feb 00:00 1 Mar 00:00");
        // Either the day or the weekday.
        assert_eq!(few("0 9 3 * mon", now), "Sun 09:00 Mon 09:00 11 Jan 09:00");
        assert_eq!(few("0 9 29 2 *", now), "29 Feb 2028 09:00 29 Feb 2032 09:00 29 Feb 2036 09:00");
        assert_eq!(cron("nope").next(now), None);
        // Every quarter of an hour stays so when clocks change, both ways.
        for day in [1_806_130_800, 1_824_876_000] {
            let mut last = day;
            for _ in 0..200 {
                let next = cron("*/15 * * * *").next(last).unwrap();
                assert_eq!(next - last, 900);
                last = next;
            }
            // Once a night all the same, even at a time skipped or repeated.
            let nights = (0..4).scan(day, |last, _| {
                *last = cron("30 2 * * *").next(*last)?;
                Some(*last)
            });
            let nights: Vec<_> = nights.collect();
            assert!(nights.windows(2).all(|w| (23 * 3600..=25 * 3600).contains(&(w[1] - w[0]))));
        }
        // 02:30 does not exist that night: once all the same.
        let night = at(150, EVERY_DAY);
        let first = night.next(1_806_130_800).unwrap();
        assert!((23 * 3600..=25 * 3600).contains(&(night.next(first).unwrap() - first)));
    }

    #[test]
    fn conversions() {
        let every = |minutes| Schedule::Every { minutes }.to_cron();
        assert_eq!(every(5).as_deref(), Some("*/5 * * * *"));
        assert_eq!(every(60).as_deref(), Some("0 * * * *"));
        assert_eq!(every(240).as_deref(), Some("0 */4 * * *"));
        assert_eq!((every(45), every(90), every(0)), (None, None, None));
        let at = |days| Schedule::At { minute: 545, days }.to_cron();
        assert_eq!(at(WEEKDAYS).as_deref(), Some("5 9 * * mon-fri"));
        assert_eq!(at(0b100_0001).as_deref(), Some("5 9 * * mon,sun"));
        assert_eq!((at(EVERY_DAY).as_deref(), at(0)), (Some("5 9 * * *"), None));
    }

    #[test]
    fn descriptions() {
        assert_eq!(Schedule::Every { minutes: 30 }.describe(), "Every 30 minutes");
        assert_eq!(Schedule::Every { minutes: 60 }.describe(), "Every hour");
        let at = |days| Schedule::At { minute: 545, days }.describe();
        assert_eq!(at(EVERY_DAY), "Every day at 09:05");
        assert_eq!(at(WEEKDAYS), "Monday to Friday at 09:05");
        assert_eq!(at(0b100_0101), "Mon, Wed, Sun at 09:05");
    }

    #[test]
    fn times_of_the_day() {
        for (text, minute) in [("9", 540), ("09:05", 545), (" 23.59 ", 1439), ("0:00", 0)] {
            assert_eq!(parse_clock(text), Some(minute), "{text}");
        }
        for text in ["", "24:00", "9:5", "9:60", "-1:00", "nine", "9:00:00", "+9"] {
            assert_eq!(parse_clock(text), None, "{text}");
        }
    }

    #[test]
    fn runs_are_remembered() {
        let dir = std::env::temp_dir().join(format!("covo-runs-{}", std::process::id()));
        let path = dir.join("deep/runs.json");
        let mut runs = Runs::load(path.clone());
        runs.set(3, Some(10)).unwrap();
        runs.set(4, Some(11)).unwrap();
        runs.set(3, None).unwrap();
        let again = Runs::load(path);
        assert_eq!((again.get(3), again.get(4)), (None, Some(11)));
        fs::remove_dir_all(dir).unwrap();
    }
}

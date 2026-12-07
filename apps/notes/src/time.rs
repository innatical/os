use std::time::{SystemTime, UNIX_EPOCH};

use crate::innatical::os::locale;

const MONTHS: [&str; 12] = [
    "January",
    "February",
    "March",
    "April",
    "May",
    "June",
    "July",
    "August",
    "September",
    "October",
    "November",
    "December",
];
const WEEKDAYS: [&str; 7] = [
    "Thursday",
    "Friday",
    "Saturday",
    "Sunday",
    "Monday",
    "Tuesday",
    "Wednesday",
];

pub fn now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs() as i64)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Civil {
    pub year: i64,
    pub month: u32,
    pub day: u32,
}

pub struct Local {
    pub days: i64,
    pub civil: Civil,
    pub minutes: i64,
}

fn local_seconds(at: i64) -> i64 {
    at + i64::from(locale::utc_offset(at)) * 60
}

pub fn local(at: i64) -> Local {
    split(local_seconds(at))
}

pub fn split(seconds: i64) -> Local {
    let days = seconds.div_euclid(86400);
    Local {
        days,
        civil: civil(days),
        minutes: seconds.rem_euclid(86400) / 60,
    }
}

pub fn civil(days: i64) -> Civil {
    let z = days + 719468;
    let era = z.div_euclid(146097);
    let doe = z - era * 146097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let month = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    let year = yoe + era * 400 + i64::from(month <= 2);
    Civil { year, month, day }
}

pub fn month_name(month: u32) -> &'static str {
    MONTHS[(month - 1) as usize]
}

fn clock(minutes: i64) -> String {
    format_clock(minutes, locale::hour12())
}

fn format_clock(minutes: i64, hour12: bool) -> String {
    let (hour, minute) = (minutes / 60, minutes % 60);
    if !hour12 {
        return format!("{hour:02}:{minute:02}");
    }
    let half = if hour < 12 { "AM" } else { "PM" };
    let hour = match hour % 12 {
        0 => 12,
        h => h,
    };
    format!("{hour}:{minute:02}\u{202f}{half}")
}

pub fn short(at: i64, today: &Local) -> String {
    let when = local(at);
    let ago = today.days - when.days;
    match ago {
        0 => clock(when.minutes),
        1 => "Yesterday".into(),
        2..7 => WEEKDAYS[when.days.rem_euclid(7) as usize].into(),
        _ if when.civil.year == today.civil.year => {
            format!("{} {}", when.civil.day, &month_name(when.civil.month)[..3])
        }
        _ => format!(
            "{} {} {}",
            when.civil.day,
            &month_name(when.civil.month)[..3],
            when.civil.year
        ),
    }
}

pub fn long(at: i64) -> String {
    let when = local(at);
    format!(
        "{} {} {} at {}",
        when.civil.day,
        month_name(when.civil.month),
        when.civil.year,
        clock(when.minutes)
    )
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Group {
    Today,
    Yesterday,
    Week,
    Month,
    Older(i64, u32),
}

impl Group {
    pub fn of(at: i64, today: &Local) -> Self {
        let when = local(at);
        match today.days - when.days {
            ..=0 => Group::Today,
            1 => Group::Yesterday,
            2..7 => Group::Week,
            7..30 => Group::Month,
            _ => Group::Older(when.civil.year, when.civil.month),
        }
    }

    pub fn title(&self, today: &Local) -> String {
        match self {
            Group::Today => "Today".into(),
            Group::Yesterday => "Yesterday".into(),
            Group::Week => "Previous 7 days".into(),
            Group::Month => "Previous 30 days".into(),
            Group::Older(year, month) if *year == today.civil.year => month_name(*month).into(),
            Group::Older(year, month) => format!("{} {year}", month_name(*month)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dates_are_civil() {
        assert_eq!(
            civil(0),
            Civil {
                year: 1970,
                month: 1,
                day: 1
            }
        );
        assert_eq!(
            civil(1_772_323_200 / 86400),
            Civil {
                year: 2026,
                month: 3,
                day: 1
            }
        );
    }

    #[test]
    fn clocks_follow_the_reader() {
        assert_eq!(format_clock(14 * 60 + 5, false), "14:05");
        assert_eq!(format_clock(14 * 60 + 5, true), "2:05\u{202f}PM");
        assert_eq!(format_clock(5, true), "12:05\u{202f}AM");
    }

    #[test]
    fn weekdays_line_up() {
        assert_eq!(WEEKDAYS[0], "Thursday");
        assert_eq!(
            WEEKDAYS[(1_772_323_200_i64 / 86400).rem_euclid(7) as usize],
            "Sunday"
        );
    }
}

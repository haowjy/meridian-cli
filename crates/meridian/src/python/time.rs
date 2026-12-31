//! `2026-12-27T21:46:17.123Z`, and what else ISO 8601 allows for the same.

/// In milliseconds since 1970.
pub fn read(text: &str) -> Option<u64> {
    let text = text.trim();
    let (date, time) = text.split_once(['T', ' '])?;
    let mut date = date.splitn(3, '-').map(|it| it.parse::<i64>().ok());
    let (year, month, day) = (date.next()??, date.next()??, date.next()??);
    if !(1..=12).contains(&month) || !(1..=31).contains(&day) {
        return None;
    }
    let zone = time.find(['Z', 'z', '+', '-']);
    let (time, zone) = time.split_at(zone.unwrap_or(time.len()));
    let (time, fraction) = time.split_once('.').unwrap_or((time, ""));
    let mut time = time.splitn(3, ':').map(|it| it.parse::<i64>().ok());
    let (hour, minute) = (time.next()??, time.next()??);
    let second = time.next().unwrap_or(Some(0))?;
    let mut milliseconds = 0;
    for at in 0..3 {
        let digit = fraction.chars().nth(at).unwrap_or('0').to_digit(10)?;
        milliseconds = milliseconds * 10 + i64::from(digit);
    }
    let minutes = days(year, month, day) * 24 * 60 + hour * 60 + minute - offset(zone)?;
    let milliseconds = (minutes * 60 + second) * 1000 + milliseconds;
    u64::try_from(milliseconds).ok()
}

/// In minutes. Without one it is UTC.
fn offset(zone: &str) -> Option<i64> {
    let sign = match zone.chars().next() {
        None | Some('Z' | 'z') => return Some(0),
        Some('-') => -1,
        Some(_) => 1,
    };
    let digits: String = zone[1..].chars().filter(|it| *it != ':').collect();
    let (hours, minutes) = digits.split_at_checked(2)?;
    let minutes: i64 = match minutes {
        "" => 0,
        minutes => minutes.parse().ok()?,
    };
    Some(sign * (hours.parse::<i64>().ok()? * 60 + minutes))
}

/// Since 1970. The inverse of `wire::utc`: years begin in March, so that a leap day is a year's last.
fn days(year: i64, month: i64, day: i64) -> i64 {
    let year = if month <= 2 { year - 1 } else { year };
    let era = year.div_euclid(400);
    let of_era = year.rem_euclid(400);
    let month = (month + 9) % 12;
    let of_year = (153 * month + 2) / 5 + day - 1;
    era * 146_097 + of_era * 365 + of_era / 4 - of_era / 100 + of_year - 719_468
}

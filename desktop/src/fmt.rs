//! Localized numbers, sizes and times, as JavaScript's `Intl` writes them
//! (RelativeTimeFormat numeric "auto", NumberFormat units, percent), for the 8 languages.
//! Close to what a browser prints, not a full CLDR implementation.

#[derive(Clone, Copy)]
enum Unit {
    Year,
    Month,
    Week,
    Day,
    Hour,
    Minute,
}

const UNITS: [(Unit, f64); 6] = [
    (Unit::Year, 31_536_000.),
    (Unit::Month, 2_592_000.),
    (Unit::Week, 604_800.),
    (Unit::Day, 86_400.),
    (Unit::Hour, 3_600.),
    (Unit::Minute, 60.),
];

/// JavaScript's Math.round (halves go up).
fn js_round(x: f64) -> i64 {
    (x + 0.5).floor() as i64
}

/// A number with at most `digits` decimals, in the language's style.
pub fn number(x: f64, digits: u32, lang: &str) -> String {
    let scale = 10f64.powi(digits as i32);
    let v = (x * scale).round() / scale;
    let mut s = format!("{v:.*}", digits as usize);
    if s.contains('.') {
        s = s.trim_end_matches('0').trim_end_matches('.').to_string();
    }
    if s == "-0" {
        s = "0".into();
    }
    if matches!(lang, "es" | "vi" | "ru") {
        s.replace('.', ",")
    } else {
        s
    }
}

/// Russian plural forms: 0 for 1, 21, 31…; 1 for 2–4, 22–24…; 2 for the rest.
fn ru_form(n: u64) -> usize {
    match (n % 10, n % 100) {
        (1, r) if r != 11 => 0,
        (2..=4, r) if !(12..=14).contains(&r) => 1,
        _ => 2,
    }
}

/// The Russian word of `unit` for `n`, from its three plural forms.
fn ru_word(n: u64, forms: [&'static str; 3]) -> &'static str {
    forms[ru_form(n)]
}

fn unit_word(unit: Unit, n: i64, lang: &str) -> &'static str {
    let one = n.abs() == 1;
    match (lang, unit) {
        // Accusative, as in "2 часа назад" and "через 1 минуту".
        ("ru", u) => ru_word(
            n.unsigned_abs(),
            match u {
                Unit::Year => ["год", "года", "лет"],
                Unit::Month => ["месяц", "месяца", "месяцев"],
                Unit::Week => ["неделю", "недели", "недель"],
                Unit::Day => ["день", "дня", "дней"],
                Unit::Hour => ["час", "часа", "часов"],
                Unit::Minute => ["минуту", "минуты", "минут"],
            },
        ),
        ("ko", Unit::Year) => "년",
        ("ko", Unit::Month) => "개월",
        ("ko", Unit::Week) => "주",
        ("ko", Unit::Day) => "일",
        ("ko", Unit::Hour) => "시간",
        ("ko", Unit::Minute) => "분",
        ("ja", Unit::Year) => "年",
        ("ja", Unit::Month) => "か月",
        ("ja", Unit::Week) => "週間",
        ("ja", Unit::Day) => "日",
        ("ja", Unit::Hour) => "時間",
        ("ja", Unit::Minute) => "分",
        ("zh-CN", Unit::Year) => "年",
        ("zh-CN", Unit::Month) => "个月",
        ("zh-CN", Unit::Week) => "周",
        ("zh-CN", Unit::Day) => "天",
        ("zh-CN", Unit::Hour) => "小时",
        ("zh-CN", Unit::Minute) => "分钟",
        ("es", Unit::Year) => {
            if one {
                "año"
            } else {
                "años"
            }
        }
        ("es", Unit::Month) => {
            if one {
                "mes"
            } else {
                "meses"
            }
        }
        ("es", Unit::Week) => {
            if one {
                "semana"
            } else {
                "semanas"
            }
        }
        ("es", Unit::Day) => {
            if one {
                "día"
            } else {
                "días"
            }
        }
        ("es", Unit::Hour) => {
            if one {
                "hora"
            } else {
                "horas"
            }
        }
        ("es", Unit::Minute) => {
            if one {
                "minuto"
            } else {
                "minutos"
            }
        }
        ("fil", Unit::Year) => "taon",
        ("fil", Unit::Month) => "buwan",
        ("fil", Unit::Week) => "linggo",
        ("fil", Unit::Day) => "araw",
        ("fil", Unit::Hour) => "oras",
        ("fil", Unit::Minute) => "minuto",
        ("vi", Unit::Year) => "năm",
        ("vi", Unit::Month) => "tháng",
        ("vi", Unit::Week) => "tuần",
        ("vi", Unit::Day) => "ngày",
        ("vi", Unit::Hour) => "giờ",
        ("vi", Unit::Minute) => "phút",
        (_, Unit::Year) => {
            if one {
                "year"
            } else {
                "years"
            }
        }
        (_, Unit::Month) => {
            if one {
                "month"
            } else {
                "months"
            }
        }
        (_, Unit::Week) => {
            if one {
                "week"
            } else {
                "weeks"
            }
        }
        (_, Unit::Day) => {
            if one {
                "day"
            } else {
                "days"
            }
        }
        (_, Unit::Hour) => {
            if one {
                "hour"
            } else {
                "hours"
            }
        }
        (_, Unit::Minute) => {
            if one {
                "minute"
            } else {
                "minutes"
            }
        }
    }
}

/// numeric "auto": the words for one unit back ("yesterday", "last week").
fn last(unit: Unit, lang: &str) -> Option<&'static str> {
    let words = match lang {
        "ko" => ["작년", "지난달", "지난주", "어제"],
        "ja" => ["昨年", "先月", "先週", "昨日"],
        "zh-CN" => ["去年", "上个月", "上周", "昨天"],
        "es" => ["el año pasado", "el mes pasado", "la semana pasada", "ayer"],
        "fil" => [
            "nakaraang taon",
            "nakaraang buwan",
            "nakaraang linggo",
            "kahapon",
        ],
        "vi" => ["năm ngoái", "tháng trước", "tuần trước", "Hôm qua"],
        "ru" => [
            "в прошлом году",
            "в прошлом месяце",
            "на прошлой неделе",
            "вчера",
        ],
        _ => ["last year", "last month", "last week", "yesterday"],
    };
    match unit {
        Unit::Year => Some(words[0]),
        Unit::Month => Some(words[1]),
        Unit::Week => Some(words[2]),
        Unit::Day => Some(words[3]),
        _ => None,
    }
}

fn relative(n: i64, unit: Unit, lang: &str) -> String {
    if n == -1
        && let Some(w) = last(unit, lang)
    {
        return w.to_string();
    }
    let a = n.abs();
    let w = unit_word(unit, n, lang);
    let past = n < 0;
    match (lang, past) {
        ("ko", true) => format!("{a}{w} 전"),
        ("ko", false) => format!("{a}{w} 후"),
        ("ja", true) => format!("{a} {w}前"),
        ("ja", false) => format!("{a} {w}後"),
        ("zh-CN", true) => format!("{a}{w}前"),
        ("zh-CN", false) => format!("{a}{w}后"),
        ("es", true) => format!("hace {a} {w}"),
        ("es", false) => format!("dentro de {a} {w}"),
        ("fil", true) => format!("{a} {w} ang nakalipas"),
        ("fil", false) => format!("sa loob ng {a} {w}"),
        ("vi", true) => format!("{a} {w} trước"),
        ("vi", false) => format!("sau {a} {w} nữa"),
        ("ru", true) => format!("{a} {w} назад"),
        ("ru", false) => format!("через {a} {w}"),
        (_, true) => format!("{a} {w} ago"),
        (_, false) => format!("in {a} {w}"),
    }
}

/// A time ago: "2 hours ago", "yesterday", "now". `when` and `now` are Unix seconds.
pub fn ago(when: i64, now: i64, lang: &str) -> String {
    if when == 0 {
        return String::new();
    }
    let diff = (when - now) as f64;
    for (unit, size) in UNITS {
        if diff.abs() >= size {
            return relative(js_round(diff / size), unit, lang);
        }
    }
    match lang {
        "ko" => "지금",
        "ja" => "今",
        "zh-CN" => "现在",
        "es" => "ahora",
        "fil" => "ngayon",
        "vi" => "bây giờ",
        "ru" => "сейчас",
        _ => "now",
    }
    .to_string()
}

/// Unix seconds of an RFC 3339 UTC time ("2026-11-20T01:12:00Z" or with fractions), or 0.
pub fn parse_rfc3339(s: &str) -> i64 {
    let b = s.as_bytes();
    if b.len() < 19 {
        return 0;
    }
    let num = |r: std::ops::Range<usize>| s.get(r).and_then(|x| x.parse::<i64>().ok());
    let (Some(y), Some(mo), Some(d), Some(h), Some(mi), Some(se)) = (
        num(0..4),
        num(5..7),
        num(8..10),
        num(11..13),
        num(14..16),
        num(17..19),
    ) else {
        return 0;
    };
    // Days from civil (Howard Hinnant's algorithm, public domain).
    let y = if mo <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let mp = (mo + 9) % 12;
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146_097 + doe - 719_468;
    days * 86_400 + h * 3600 + mi * 60 + se
}

/// RFC 3339 UTC text for Unix seconds (the inverse of `parse_rfc3339`).
#[cfg(test)]
fn rfc3339(secs: i64) -> String {
    let days = secs.div_euclid(86_400);
    let rem = secs.rem_euclid(86_400);
    // Civil from days (Howard Hinnant's algorithm, public domain).
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + if m <= 2 { 1 } else { 0 };
    format!(
        "{y:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}.000Z",
        rem / 3600,
        rem % 3600 / 60,
        rem % 60
    )
}

/// A value with a short unit: "52.4 MB" (en), "52.4MB" (ko), "52,4 MB" (es).
fn with_unit(value: String, unit: &str, lang: &str) -> String {
    match lang {
        "ko" | "zh-CN" => format!("{value}{unit}"),
        _ => format!("{value} {unit}"),
    }
}

/// Bytes as GB, MB, kB or bytes.
pub fn size(bytes: u64, lang: &str) -> String {
    let b = bytes as f64;
    for (unit, n) in [("GB", 1e9), ("MB", 1e6), ("kB", 1e3)] {
        if b >= n {
            return with_unit(number(b / n, 1, lang), unit, lang);
        }
    }
    let unit = match lang {
        "ko" => "바이트",
        "zh-CN" => "字节",
        "es" | "ru" => "B",
        _ => "byte",
    };
    with_unit(bytes.to_string(), unit, lang)
}

/// Memory in MiB as "512 MB" or "1.5 GB"; "—" for none.
pub fn mib(m: Option<u64>, lang: &str) -> String {
    match m {
        None => "—".into(),
        Some(m) if m >= 1024 => with_unit(number(m as f64 / 1024., 1, lang), "GB", lang),
        Some(m) => with_unit(number(m as f64, 1, lang), "MB", lang),
    }
}

/// A percent: 12.5 → "12.5%".
pub fn percent(p: f64, lang: &str) -> String {
    let v = number(p, 1, lang);
    match lang {
        "es" => format!("{v} %"),
        "ru" => format!("{v}\u{a0}%"),
        _ => format!("{v}%"),
    }
}

fn short_unit(unit: Unit, n: i64, lang: &str) -> String {
    let w = match (lang, unit) {
        ("ko", Unit::Day) => "일",
        ("ko", Unit::Hour) => "시간",
        ("ko", _) => "분",
        ("ja", Unit::Day) => "日",
        ("ja", Unit::Hour) => "時間",
        ("ja", _) => "分",
        ("zh-CN", Unit::Day) => "天",
        ("zh-CN", Unit::Hour) => "小时",
        ("zh-CN", _) => "分钟",
        ("es", Unit::Day) => "d",
        ("es", Unit::Hour) => "h",
        ("es", _) => "min",
        ("fil", Unit::Day) => "araw",
        ("fil", Unit::Hour) => "oras",
        ("fil", _) => "min",
        ("vi", Unit::Day) => "ngày",
        ("vi", Unit::Hour) => "giờ",
        ("vi", _) => "phút",
        ("ru", Unit::Day) => "дн.",
        ("ru", Unit::Hour) => "ч",
        ("ru", _) => "мин",
        (_, Unit::Day) => {
            if n == 1 {
                "day"
            } else {
                "days"
            }
        }
        (_, Unit::Hour) => "hr",
        (_, _) => "min",
    };
    with_unit(n.to_string(), w, lang)
}

/// A duration: "2 hr 6 min", "3 min", "2 days"; "—" for none.
pub fn duration(secs: Option<u64>, lang: &str) -> String {
    let Some(secs) = secs else {
        return "—".into();
    };
    let s = secs as i64;
    if s >= 86_400 {
        return short_unit(Unit::Day, s / 86_400, lang);
    }
    if s >= 3600 {
        return format!(
            "{} {}",
            short_unit(Unit::Hour, s / 3600, lang),
            short_unit(Unit::Minute, s % 3600 / 60, lang)
        );
    }
    short_unit(Unit::Minute, (s / 60).max(1), lang)
}

/// `n` days, hours or minutes with the unit's long name, as Intl's NumberFormat
/// (`unitDisplay: "long"`) writes it: "36 hours", "1일", "36 na oras".
fn long_unit(unit: Unit, n: u64, lang: &str) -> String {
    let one = n == 1;
    let (word, joined) = match (lang, unit) {
        ("ko", Unit::Day) => ("일", true),
        ("ko", Unit::Hour) => ("시간", true),
        ("ko", _) => ("분", true),
        ("ja", Unit::Day) => ("日", false),
        ("ja", Unit::Hour) => ("時間", false),
        ("ja", _) => ("分", false),
        ("zh-CN", Unit::Day) => ("天", true),
        ("zh-CN", Unit::Hour) => ("小时", true),
        ("zh-CN", _) => ("分钟", true),
        ("es", Unit::Day) => (if one { "día" } else { "días" }, false),
        ("es", Unit::Hour) => (if one { "hora" } else { "horas" }, false),
        ("es", _) => (if one { "minuto" } else { "minutos" }, false),
        // Filipino links a number that ends in 4, 6 or 9 to its unit with "na".
        ("fil", u) => {
            let word = match u {
                Unit::Day => "araw",
                Unit::Hour => "oras",
                _ => "minuto",
            };
            return match n % 10 {
                4 | 6 | 9 => format!("{n} na {word}"),
                _ => format!("{n} {word}"),
            };
        }
        ("vi", Unit::Day) => ("ngày", false),
        ("vi", Unit::Hour) => ("tiếng", false),
        ("vi", _) => ("phút", false),
        ("ru", u) => (
            ru_word(
                n,
                match u {
                    Unit::Day => ["день", "дня", "дней"],
                    Unit::Hour => ["час", "часа", "часов"],
                    _ => ["минута", "минуты", "минут"],
                },
            ),
            false,
        ),
        (_, Unit::Day) => (if one { "day" } else { "days" }, false),
        (_, Unit::Hour) => (if one { "hour" } else { "hours" }, false),
        (_, _) => (if one { "minute" } else { "minutes" }, false),
    };
    if joined {
        format!("{n}{word}")
    } else {
        format!("{n} {word}")
    }
}

/// How long an image stays unused before it is compressed: whole days, else whole
/// hours, else minutes ("7 days", "36 hours", "90 minutes").
pub fn age(secs: u64, lang: &str) -> String {
    if secs > 0 && secs.is_multiple_of(86_400) {
        long_unit(Unit::Day, secs / 86_400, lang)
    } else if secs > 0 && secs.is_multiple_of(3600) {
        long_unit(Unit::Hour, secs / 3600, lang)
    } else {
        let minutes = ((secs as f64 / 60.).round() as u64).max(1);
        long_unit(Unit::Minute, minutes, lang)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ages_read_like_intl_long_units() {
        assert_eq!(age(604_800, "en"), "7 days");
        assert_eq!(age(86_400, "en"), "1 day");
        assert_eq!(age(129_600, "en"), "36 hours");
        assert_eq!(age(90, "en"), "2 minutes");
        assert_eq!(age(30, "en"), "1 minute");
        assert_eq!(age(129_600, "ko"), "36시간");
        assert_eq!(age(86_400, "ja"), "1 日");
        assert_eq!(age(3600, "zh-CN"), "1小时");
        assert_eq!(age(86_400, "es"), "1 día");
        assert_eq!(age(129_600, "fil"), "36 na oras");
        assert_eq!(age(604_800, "fil"), "7 araw");
        assert_eq!(age(3600, "vi"), "1 tiếng");
        assert_eq!(age(604_800, "ru"), "7 дней");
        assert_eq!(age(86_400, "ru"), "1 день");
        assert_eq!(age(129_600, "ru"), "36 часов");
        assert_eq!(age(90, "ru"), "2 минуты");
        assert_eq!(age(21 * 60, "ru"), "21 минута");
        assert_eq!(age(11 * 60, "ru"), "11 минут");
    }

    #[test]
    fn times_read_like_the_browser() {
        let now = 1_800_000_000;
        assert_eq!(ago(now - 7200, now, "en"), "2 hours ago");
        assert_eq!(ago(now - 86_400, now, "en"), "yesterday");
        assert_eq!(ago(now - 30, now, "en"), "now");
        assert_eq!(ago(now - 7200, now, "ko"), "2시간 전");
        assert_eq!(ago(0, now, "en"), "");
        assert_eq!(ago(now - 7200, now, "ru"), "2 часа назад");
        assert_eq!(ago(now - 5 * 3600, now, "ru"), "5 часов назад");
        assert_eq!(ago(now - 60, now, "ru"), "1 минуту назад");
        assert_eq!(ago(now + 22 * 86_400, now, "ru"), "через 3 недели");
        assert_eq!(ago(now - 86_400, now, "ru"), "вчера");
        assert_eq!(ago(now - 30, now, "ru"), "сейчас");
    }

    #[test]
    fn sizes_and_memory() {
        assert_eq!(size(52_400_000, "en"), "52.4 MB");
        assert_eq!(size(52_400_000, "ko"), "52.4MB");
        assert_eq!(size(52_400_000, "es"), "52,4 MB");
        assert_eq!(size(512, "en"), "512 byte");
        assert_eq!(mib(Some(1536), "en"), "1.5 GB");
        assert_eq!(mib(None, "en"), "—");
        assert_eq!(percent(12.5, "en"), "12.5%");
        assert_eq!(duration(Some(7560), "en"), "2 hr 6 min");
        assert_eq!(size(52_400_000, "ru"), "52,4 MB");
        assert_eq!(size(512, "ru"), "512 B");
        assert_eq!(percent(12.5, "ru"), "12,5\u{a0}%");
        assert_eq!(duration(Some(7560), "ru"), "2 ч 6 мин");
        assert_eq!(duration(Some(2 * 86_400), "ru"), "2 дн.");
    }

    #[test]
    fn rfc3339_round_trips() {
        let t = parse_rfc3339("2026-11-20T01:12:00Z");
        assert_eq!(rfc3339(t), "2026-11-20T01:12:00.000Z");
        assert_eq!(parse_rfc3339("x"), 0);
    }
}

// Time, date, timers, alarms, reminders and a stopwatch, all local.
// Pending timers are kept in timers.json in the config directory: Jarvis restarts whenever the
// settings change, and a reminder must survive that. Only jarvis-app runs the scheduler.

use std::path::PathBuf;
use std::time::Duration;

use chrono::{Datelike, Local, NaiveDateTime, TimeZone, Timelike};
use once_cell::sync::Lazy;
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};

use super::text::{absorb_compound, normalize};
use super::ActionError;
use crate::{assistant_config, APP_CONFIG_DIR};

const FILE_NAME: &str = "timers.json";
const MAX_TIMERS: usize = 20;
const MAX_SECONDS: u64 = 7 * 24 * 3600;

// ---------------------------------------------------------------- Russian words for numbers

const UNITS: [&str; 10] = ["ноль", "один", "два", "три", "четыре", "пять", "шесть", "семь", "восемь", "девять"];
const TEENS: [&str; 10] = [
    "десять", "одиннадцать", "двенадцать", "тринадцать", "четырнадцать", "пятнадцать", "шестнадцать",
    "семнадцать", "восемнадцать", "девятнадцать",
];
const TENS: [&str; 10] = ["", "", "двадцать", "тридцать", "сорок", "пятьдесят", "шестьдесят", "семьдесят", "восемьдесят", "девяносто"];
const HUNDREDS: [&str; 10] = ["", "сто", "двести", "триста", "четыреста", "пятьсот", "шестьсот", "семьсот", "восемьсот", "девятьсот"];

// 0..999 in words; `feminine` for "одна минута", "две секунды"
pub fn words(n: u32, feminine: bool) -> String {
    let n = n % 1000;
    if n == 0 {
        return UNITS[0].into();
    }
    let mut parts: Vec<&str> = Vec::new();
    if n >= 100 {
        parts.push(HUNDREDS[(n / 100) as usize]);
    }
    let rest = n % 100;
    if (10..20).contains(&rest) {
        parts.push(TEENS[(rest - 10) as usize]);
    } else {
        if rest >= 20 {
            parts.push(TENS[(rest / 10) as usize]);
        }
        match (rest % 10, feminine) {
            (0, _) => {}
            (1, true) => parts.push("одна"),
            (2, true) => parts.push("две"),
            (u, _) => parts.push(UNITS[u as usize]),
        }
    }
    parts.join(" ")
}

// "минута" / "минуты" / "минут"
pub fn plural<'a>(n: u32, one: &'a str, few: &'a str, many: &'a str) -> &'a str {
    if (11..=14).contains(&(n % 100)) {
        return many;
    }
    match n % 10 {
        1 => one,
        2..=4 => few,
        _ => many,
    }
}

fn counted(n: u32, feminine: bool, forms: (&str, &str, &str)) -> String {
    format!("{} {}", words(n, feminine), plural(n, forms.0, forms.1, forms.2))
}

const HOURS: (&str, &str, &str) = ("час", "часа", "часов");
const MINUTES: (&str, &str, &str) = ("минута", "минуты", "минут");
const SECONDS: (&str, &str, &str) = ("секунда", "секунды", "секунд");

// "девятнадцать часов сорок две минуты"
pub fn time_words(hour: u32, minute: u32) -> String {
    if minute == 0 {
        format!("ровно {}", counted(hour, false, HOURS))
    } else {
        format!("{} {}", counted(hour, false, HOURS), counted(minute, true, MINUTES))
    }
}

// "один час тридцать минут", "сорок пять секунд"
pub fn duration_words(total: u64) -> String {
    let (h, m, s) = ((total / 3600) as u32, ((total % 3600) / 60) as u32, (total % 60) as u32);
    let mut parts = Vec::new();
    if h > 0 {
        parts.push(counted(h, false, HOURS));
    }
    if m > 0 {
        parts.push(counted(m, true, MINUTES));
    }
    if s > 0 || parts.is_empty() {
        parts.push(counted(s, true, SECONDS));
    }
    parts.join(" ")
}

const ORDINALS: [&str; 20] = [
    "", "первое", "второе", "третье", "четвёртое", "пятое", "шестое", "седьмое", "восьмое", "девятое", "десятое",
    "одиннадцатое", "двенадцатое", "тринадцатое", "четырнадцатое", "пятнадцатое", "шестнадцатое", "семнадцатое",
    "восемнадцатое", "девятнадцатое",
];
const MONTHS: [&str; 12] = [
    "января", "февраля", "марта", "апреля", "мая", "июня", "июля", "августа", "сентября", "октября", "ноября", "декабря",
];
const WEEKDAYS: [&str; 7] = ["понедельник", "вторник", "среда", "четверг", "пятница", "суббота", "воскресенье"];

// "двадцать четвёртое"
fn day_words(day: u32) -> String {
    match day {
        1..=19 => ORDINALS[day as usize].into(),
        20 => "двадцатое".into(),
        30 => "тридцатое".into(),
        21..=29 => format!("двадцать {}", ORDINALS[(day - 20) as usize]),
        31 => "тридцать первое".into(),
        _ => day.to_string(),
    }
}

// "что у меня сегодня": the day, the time, the nearest timer and the latest notes, offline
pub fn summary_speech(now: NaiveDateTime, notes: &[String]) -> String {
    let notes = if notes.is_empty() { "Заметок нет.".to_string() } else { format!("Последние заметки: {}.", notes.join("; ")) };
    format!("{} {} {} {}", date_speech(now), now_speech(now), left_speech(), notes)
}

pub fn now_speech(now: NaiveDateTime) -> String {
    format!("Сейчас {}.", time_words(now.hour(), now.minute()))
}

pub fn date_speech(now: NaiveDateTime) -> String {
    let d = now.date();
    format!(
        "Сегодня {}, {} {}.",
        WEEKDAYS[d.weekday().num_days_from_monday() as usize],
        day_words(d.day()),
        MONTHS[d.month0() as usize]
    )
}

// ---------------------------------------------------------------- parsing spoken times

// "20 5" (normalize turns "двадцать пять" into two numbers) -> 25.
// "100 20 5" ("сто двадцать пять") -> 125. A clock pair such as "7 30" stays split.
fn numbers_joined(tokens: &[String]) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for t in tokens {
        if let (Some(last), Ok(n)) = (out.last().and_then(|l| l.parse::<u32>().ok()), t.parse::<u32>()) {
            if let Some(joined) = absorb_compound(last, n) {
                *out.last_mut().unwrap() = joined.to_string();
                continue;
            }
        }
        out.push(t.clone());
    }
    out
}

fn tokens(phrase: &str) -> Vec<String> {
    numbers_joined(&normalize(&mask_dotted_dates(phrase)).split_whitespace().map(String::from).collect::<Vec<_>>())
}

// "20.05.26" is a date. Rejecting only the first H.MM lets the scanner read "05.26" as 5:26.
// Replace the whole dotted date before either parser sees its digits.
fn mask_dotted_dates(phrase: &str) -> String {
    let chars: Vec<char> = phrase.chars().collect();
    let mut out = String::new();
    let mut i = 0;
    while i < chars.len() {
        if let Some(len) = dotted_date_len(&chars, i) {
            out.push_str(" дата ");
            i += len;
        } else {
            out.push(chars[i]);
            i += 1;
        }
    }
    out
}

fn dotted_date_len(chars: &[char], i: usize) -> Option<usize> {
    if i > 0 && chars[i - 1].is_ascii_digit() {
        return None;
    }
    let mut j = i;
    let mut groups = 0;
    while j < chars.len() && chars[j].is_ascii_digit() {
        while j < chars.len() && chars[j].is_ascii_digit() {
            j += 1;
        }
        groups += 1;
        if j + 1 < chars.len() && chars[j] == '.' && chars[j + 1].is_ascii_digit() {
            j += 1;
        } else {
            break;
        }
    }
    (groups >= 3).then_some(j - i)
}

// "20:05" and "20.05" become "20 5" after punctuation is stripped, then a round ten
// absorbs the minute and the alarm is 25 minutes. Keep the separator as "часов" so
// the clock parser still sees hour and minute. Duration parsing uses the raw phrase.
fn protect_digit_clocks(phrase: &str) -> String {
    let chars: Vec<char> = phrase.chars().collect();
    let mut out = String::new();
    let mut i = 0;
    while i < chars.len() {
        if let Some(len) = dotted_date_len(&chars, i) {
            out.extend(chars[i..i + len].iter().copied());
            i += len;
            continue;
        }
        if let Some((hour, minute, consumed)) = digit_clock_at(&chars, i) {
            // "минут" stops a following number from being read as the units of a zero minute.
            out.push_str(&format!("{hour} часов {minute:02} минут"));
            i += consumed;
        } else {
            out.push(chars[i]);
            i += 1;
        }
    }
    out
}

fn digit_clock_at(chars: &[char], i: usize) -> Option<(u32, u32, usize)> {
    if i > 0 && chars[i - 1].is_ascii_digit() {
        return None;
    }
    let mut j = i;
    let mut hour = 0u32;
    let mut digits = 0;
    while j < chars.len() && chars[j].is_ascii_digit() && digits < 2 {
        hour = hour * 10 + chars[j].to_digit(10)?;
        j += 1;
        digits += 1;
    }
    if digits == 0 || hour > 23 || j >= chars.len() || !matches!(chars[j], ':' | '.') {
        return None;
    }
    j += 1;
    if j + 1 >= chars.len() || !chars[j].is_ascii_digit() || !chars[j + 1].is_ascii_digit() {
        return None;
    }
    if j + 2 < chars.len() && chars[j + 2].is_ascii_digit() {
        return None;
    }
    // "20.05.2026" is a date. A bare "20.05" and "20:05" stay clock times.
    if chars[j - 1] == '.' && j + 2 < chars.len() && chars[j + 2] == '.' && j + 3 < chars.len() && chars[j + 3].is_ascii_digit() {
        return None;
    }
    let minute = chars[j].to_digit(10)? * 10 + chars[j + 1].to_digit(10)?;
    if minute > 59 {
        return None;
    }
    Some((hour, minute, j + 2 - i))
}

fn clock_tokens(phrase: &str) -> Vec<String> {
    tokens(&protect_digit_clocks(phrase))
}

fn unit_ending(rest: &str, endings: &[&str]) -> bool {
    endings.contains(&rest)
}

// Inflected units only. A prefix is not enough: "секретарю" is not seconds and "часть" is not hours.
fn unit_seconds(word: &str) -> Option<u64> {
    if let Some(rest) = word.strip_prefix("сек") {
        unit_ending(rest, &["", "унда", "унду", "унды", "унд", "ундам", "ундами", "ундах", "унде", "ундой", "ундочку", "ундочки", "ундку"]).then_some(1)
    } else if let Some(rest) = word.strip_prefix("мин") {
        unit_ending(rest, &["", "ута", "уту", "уты", "ут", "утам", "утами", "утах", "уте", "утой", "утку", "утки", "уток", "уточку", "уточек"]).then_some(60)
    } else if let Some(rest) = word.strip_prefix("час") {
        unit_ending(rest, &["", "а", "у", "е", "ы", "ов", "ам", "ами", "ах", "ом", "ик", "ика", "ок", "очек"]).then_some(3600)
    } else {
        None
    }
}

// Trailing courtesy does not change the time: "на пять пожалуйста", "на пять сэр".
const COURTESY: &[&str] = &["пожалуйста", "сэр", "мисс", "джарвис", "окей", "ок"];

fn courtesy(word: &str) -> bool {
    COURTESY.contains(&word)
}

fn next_meaningful(t: &[String], start: usize) -> Option<usize> {
    (start..t.len()).find(|i| !courtesy(&t[*i]))
}

// the first duration in the phrase ("на 5 минут", "полчаса", "час 30 минут") and the token
// range it takes
fn find_duration(t: &[String]) -> Option<(u64, usize, usize)> {
    let mut total: u64 = 0;
    let mut start: Option<usize> = None;
    let mut end = 0;
    let mut i = 0;
    while i < t.len() {
        if courtesy(&t[i]) {
            i += 1;
            continue;
        }
        let begin = i;
        let w = t[i].as_str();
        let fixed = match w {
            "полчаса" => Some(1800),
            "полминуты" => Some(30),
            "четверть" if t.get(i + 1).is_some_and(|n| n.starts_with("час")) => {
                i += 1;
                Some(900)
            }
            _ => None,
        };
        let (amount, used) = if let Some(f) = fixed {
            (Some(f), 1)
        } else if let Ok(n) = w.parse::<u64>() {
            let unit_at = next_meaningful(t, i + 1);
            let introduced = t[..i].iter().rev().find(|w| !courtesy(w)).is_some_and(|w| matches!(w.as_str(), "на" | "через"));
            // "на 5" / "через 5 пожалуйста позвонить" are minutes. A following number stays a
            // clock pair ("7 30"). An earlier stray number must not swallow "на пять минут".
            let bare_minutes = start.is_none()
                && match unit_at {
                    None => true,
                    Some(j) if t[j].parse::<u64>().is_ok() => false,
                    Some(_) => introduced,
                };
            match unit_at.and_then(|j| unit_seconds(&t[j]).map(|unit| (unit, j))) {
                Some((unit, j)) => (Some(n.saturating_mul(unit)), j + 1 - i),
                None if bare_minutes => (Some(n.saturating_mul(60)), 1),
                None => (None, 1),
            }
        } else if matches!(w, "полтора" | "полторы") {
            match t.get(i + 1).and_then(|u| unit_seconds(u)) {
                Some(unit) => (Some(unit * 3 / 2), 2),
                None => (None, 1),
            }
        } else {
            // a bare unit: "через минуту", "на час"
            (unit_seconds(w).filter(|_| w != "часов" && w != "секунд" && w != "минут"), 1)
        };
        match amount {
            Some(a) => {
                start.get_or_insert(begin);
                total = total.saturating_add(a);
                i += used;
                end = i;
            }
            None if start.is_some() => break,
            None => i += 1,
        }
    }
    start.filter(|_| total > 0).map(|s| (total, s, end))
}

fn clock_unit_seconds(word: &str) -> Option<u64> {
    // These aliases are qualifiers next to a clock number, not bare duration
    // components: "через пять минут часики забрать" must stay five minutes.
    match word {
        "секундка" | "секундки" | "секундок" | "секундочка" | "секундочек" => Some(1),
        "минутка" | "минуточка" | "минуточки" => Some(60),
        "часики" | "часиков" | "часка" | "часку" | "часком" | "часке" | "часки"
        | "часков" | "часочка" | "часочку" | "часочке" | "часочком" | "часочки" => Some(3600),
        _ => unit_seconds(word),
    }
}

// "в 7 30 утра", "на 19 00", "в 8 вечера", "в полночь" -> (hour, minute) and the token range
fn find_clock_time(t: &[String]) -> Option<(u32, u32, usize, usize)> {
    for i in 0..t.len() {
        // Named times are not numbers: "в полдень" must not fall through as an unknown hour.
        match t[i].as_str() {
            "полдень" => return Some((12, 0, i, i + 1)),
            "полночь" => return Some((0, 0, i, i + 1)),
            _ => {}
        }
        let hour_at = if matches!(t[i].as_str(), "в" | "на" | "к") { i + 1 } else { continue };
        let Some(mut hour) = t.get(hour_at).and_then(|h| h.parse::<u32>().ok()).filter(|h| *h < 24) else { continue };
        // "8 часов" / "8 утра" are clearly clock times; a bare number needs a unit-free context
        if matches!(t.get(hour_at + 1).and_then(|u| clock_unit_seconds(u)), Some(1 | 60)) {
            continue;
        }
        let mut end = hour_at + 1;
        // An explicit time-of-day qualifier disambiguates colloquial hour
        // forms without consuming reminder text such as "часть доклада".
        if t.get(end).is_some_and(|w| {
            clock_unit_seconds(w) == Some(3600)
                || (w.starts_with("час")
                    && t.get(end + 1).is_some_and(|next| {
                        matches!(next.as_str(), "утра" | "дня" | "вечера" | "ночи")
                    }))
        }) {
            end += 1;
        }
        let mut minute = 0;
        if let Some(m) = t.get(end).and_then(|m| m.parse::<u32>().ok()).filter(|m| *m < 60) {
            // "одиннадцать ноль пять" is 11:05. A zero minute must not swallow the units.
            if m == 0 {
                if let Some(units) = t.get(end + 1).and_then(|u| u.parse::<u32>().ok()).filter(|u| *u < 10) {
                    minute = units;
                    end += 2;
                } else {
                    minute = 0;
                    end += 1;
                }
            } else {
                minute = m;
                end += 1;
            }
            if t.get(end).and_then(|w| clock_unit_seconds(w)) == Some(60) {
                end += 1;
            }
        }
        match t.get(end).map(|s| s.as_str()) {
            Some("утра") => {
                if hour == 12 {
                    hour = 0;
                }
                end += 1;
            }
            // 1–11 дня/вечера are afternoon and evening. 12 дня is noon; 12 вечера is
            // midnight, not noon — adding 12 must wrap, the same way 12 ночи does.
            Some("дня") => {
                if hour < 12 {
                    hour += 12;
                }
                end += 1;
            }
            Some("вечера") => {
                if hour == 12 {
                    hour = 0;
                } else if hour < 12 {
                    hour += 12;
                }
                end += 1;
            }
            Some("ночи") => {
                if hour == 12 {
                    hour = 0;
                }
                end += 1;
            }
            _ => {}
        }
        return Some((hour, minute, i, end));
    }
    None
}

// seconds from `now` to the next hour:minute (tomorrow if it has passed today)
pub fn seconds_until(now: NaiveDateTime, hour: u32, minute: u32) -> u64 {
    let today = now.date().and_hms_opt(hour, minute, 0).expect("valid time");
    let target = if today > now { today } else { today + chrono::Duration::days(1) };
    (target - now).num_seconds().max(1) as u64
}

const LABEL_FILLERS: &[&str] = &["мне", "что", "чтобы", "о", "об", "про", "том", "нужно", "надо", "пожалуйста"];

fn label_after(t: &[String], end: usize) -> String {
    let rest = &t[end.min(t.len())..];
    let start = rest.iter().position(|w| !LABEL_FILLERS.contains(&w.as_str()) && !courtesy(w)).unwrap_or(rest.len());
    rest[start..].join(" ")
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    Timer,
    Alarm,
    Reminder,
}

impl Kind {
    pub fn parse(s: &str) -> Option<Kind> {
        match s {
            "timer" => Some(Kind::Timer),
            "alarm" => Some(Kind::Alarm),
            "reminder" => Some(Kind::Reminder),
            _ => None,
        }
    }
}

// "поставь таймер на 5 минут", "разбуди в 7 30", "напомни через час позвонить маме"
pub fn parse_request(kind: Kind, phrase: &str, now: NaiveDateTime) -> Result<(u64, String), ActionError> {
    let t = tokens(phrase);
    let clock_t = clock_tokens(phrase);
    let by_duration = find_duration(&t).map(|(secs, _, end)| (secs, end, false));
    let clock = find_clock_time(&clock_t);
    // Only the scheduling clause can override the clock, not the reminder body.
    let prefix_end = clock.map_or(clock_t.len(), |(_, _, start, _)| start);
    let by_clock = clock.map(|(h, m, _, mut end)| {
        let trailing_tomorrow = clock_t.get(end).is_some_and(|w| w == "завтра");
        let tomorrow = trailing_tomorrow || clock_t[..end].iter().any(|w| w == "завтра");
        if trailing_tomorrow {
            end += 1;
        }
        let mut secs = seconds_until(now, h, m);
        let today_left = (now.date().succ_opt().expect("date").and_hms_opt(0, 0, 0).expect("midnight") - now).num_seconds() as u64;
        if tomorrow && secs < today_left {
            secs += 24 * 3600;
        }
        (secs, end, true)
    });
    let found = match kind {
        Kind::Timer => by_duration,
        Kind::Alarm => by_clock.or(by_duration),
        // "через ..." is a duration, "в ..." a clock time
        Kind::Reminder => {
            if clock_t[..prefix_end].iter().any(|w| w == "через") {
                by_duration.or(by_clock)
            } else {
                by_clock.or(by_duration)
            }
        }
    };
    let (seconds, end, from_clock) = found.ok_or_else(|| ActionError::NotFound("не расслышал время".into()))?;
    if seconds > MAX_SECONDS {
        return Err(ActionError::Denied("можно ставить не больше чем на неделю".into()));
    }
    let label_tokens = if from_clock { &clock_t } else { &t };
    let label = if kind == Kind::Reminder { label_after(label_tokens, end) } else { String::new() };
    if kind == Kind::Reminder && label.is_empty() {
        return Err(ActionError::NotFound("не расслышал, о чём напомнить".into()));
    }
    Ok((seconds, label))
}

// ---------------------------------------------------------------- scheduler

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Entry {
    // unix seconds
    pub due: i64,
    pub kind: Kind,
    #[serde(default)]
    pub text: String,
    // what was asked, for the announcement: "таймер на пять минут"
    #[serde(default)]
    pub seconds: u64,
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct Saved {
    timers: Vec<Entry>,
    // unix seconds when the stopwatch was started
    stopwatch: Option<i64>,
}

static STATE: Lazy<Mutex<Saved>> = Lazy::new(|| Mutex::new(Saved::default()));
// a timer missed by more than this (the computer was off) is dropped instead of announced:
// "время вышло" hours later only confuses
const STALE_SECS: i64 = 10 * 60;

// (to announce, missed long ago); `timers` keeps the rest
pub fn take_due(timers: &mut Vec<Entry>, now: i64) -> (Vec<Entry>, Vec<Entry>) {
    let (due, left): (Vec<Entry>, Vec<Entry>) = timers.drain(..).partition(|e| e.due <= now);
    *timers = left;
    due.into_iter().partition(|e| now.saturating_sub(e.due) <= STALE_SECS)
}

static SCHEDULER: Lazy<()> = Lazy::new(|| {
    std::thread::spawn(|| loop {
        std::thread::sleep(Duration::from_secs(1));
        let fire: Vec<Entry> = {
            let mut st = STATE.lock();
            let (fire, stale) = take_due(&mut st.timers, Local::now().timestamp());
            for e in &stale {
                info!("Timer missed while Jarvis was off, dropped: {:?}", e);
            }
            if !fire.is_empty() || !stale.is_empty() {
                save(&st);
            }
            fire
        };
        for e in fire {
            announce(&e);
        }
    });
});

fn file() -> Option<PathBuf> {
    APP_CONFIG_DIR.get().map(|d| d.join(FILE_NAME))
}

fn save(st: &Saved) {
    if let Some(p) = file() {
        match serde_json::to_string_pretty(st) {
            Ok(json) => {
                if let Err(e) = crate::storage::atomic_write(&p, json.as_bytes()) {
                    warn!("Timers: cannot save {}: {}", p.display(), e);
                }
            }
            Err(e) => warn!("Timers: {}", e),
        }
    }
}

// jarvis-app at startup: timers set before a restart keep running; ones missed by a few
// minutes are announced at once, older ones dropped
pub fn restore() {
    if let Some(p) = file() {
        if let Ok(text) = std::fs::read_to_string(&p) {
            match serde_json::from_str::<Saved>(&text) {
                Ok(saved) => {
                    info!("Timers: {} restored", saved.timers.len());
                    *STATE.lock() = saved;
                }
                Err(e) => warn!("Timers: {} is broken ({}), starting empty", p.display(), e),
            }
        }
    }
    Lazy::force(&SCHEDULER);
}

fn capitalized(s: &str) -> String {
    let mut c = s.chars();
    c.next().map(|f| f.to_uppercase().chain(c).collect()).unwrap_or_default()
}

pub fn announcement(e: &Entry, address: &str) -> String {
    let a = capitalized(address);
    match e.kind {
        Kind::Timer => format!("{}, время вышло: таймер на {}.", a, duration_words(e.seconds)),
        Kind::Alarm => {
            let at = Local.timestamp_opt(e.due, 0).single().map(|d| d.naive_local());
            let when = at.map(|d| format!(" Сейчас {}.", time_words(d.hour(), d.minute()))).unwrap_or_default();
            format!("{}, будильник.{} Пора.", a, when)
        }
        Kind::Reminder => format!("{}, напоминаю: {}.", a, e.text),
    }
}

fn announce(e: &Entry) {
    let text = announcement(e, &assistant_config::address());
    info!("Timer fired: {:?}", e);
    super::platform::notify("Джарвис", &text);
    #[cfg(feature = "reqwest")]
    {
        // an alarm is said twice: the first time may go unheard
        let times = if e.kind == Kind::Alarm { 2 } else { 1 };
        for _ in 0..times {
            crate::tts::speak(&text);
        }
    }
}

pub fn add(kind: Kind, seconds: u64, text: &str) -> Result<String, ActionError> {
    if seconds == 0 || seconds > MAX_SECONDS {
        return Err(ActionError::Denied("можно ставить от секунды до недели".into()));
    }
    Lazy::force(&SCHEDULER);
    let now = Local::now();
    let entry = Entry { due: now.timestamp() + seconds as i64, kind, text: text.trim().to_string(), seconds };
    {
        let mut st = STATE.lock();
        if st.timers.len() >= MAX_TIMERS {
            return Err(ActionError::Denied("слишком много таймеров, отмените старые".into()));
        }
        st.timers.push(entry.clone());
        save(&st);
    }
    let due = (now + chrono::Duration::seconds(seconds as i64)).naive_local();
    Ok(match kind {
        Kind::Timer => format!("Таймер на {} поставлен.", duration_words(seconds)),
        Kind::Alarm => format!("Будильник на {}.", time_words(due.hour(), due.minute())),
        Kind::Reminder => format!("Напомню через {}.", duration_words(seconds)),
    })
}

pub fn left_speech() -> String {
    let st = STATE.lock();
    let now = Local::now().timestamp();
    let Some(next) = st.timers.iter().min_by_key(|e| e.due) else {
        return "Таймеров нет.".into();
    };
    let what = match next.kind {
        Kind::Timer => "до конца таймера",
        Kind::Alarm => "до будильника",
        Kind::Reminder => "до напоминания",
    };
    let more = if st.timers.len() > 1 { format!(" Всего таймеров: {}.", words(st.timers.len() as u32, false)) } else { String::new() };
    format!("{} {}.{}", capitalized(what), duration_words(next.due.saturating_sub(now).max(0) as u64), more)
}

pub fn cancel_all() -> String {
    let mut st = STATE.lock();
    let n = st.timers.len();
    st.timers.clear();
    save(&st);
    if n == 0 { "Таймеров не было.".into() } else { "Все таймеры и напоминания отменены.".into() }
}

pub fn stopwatch_start() -> String {
    let mut st = STATE.lock();
    st.stopwatch = Some(Local::now().timestamp());
    save(&st);
    "Засекаю.".into()
}

pub fn stopwatch_stop() -> String {
    let mut st = STATE.lock();
    match st.stopwatch.take() {
        Some(started) => {
            save(&st);
            format!("Прошло {}.", duration_words(Local::now().timestamp().saturating_sub(started).max(0) as u64))
        }
        None => "Секундомер не запущен.".into(),
    }
}

// Action::Clock { what }
pub const CLOCK_QUERIES: &[&str] = &["time", "date", "left", "cancel", "stopwatch_start", "stopwatch_stop", "summary"];

pub fn query(what: &str) -> Result<String, ActionError> {
    let now = Local::now().naive_local();
    Ok(match what {
        "time" => now_speech(now),
        "date" => date_speech(now),
        "left" => left_speech(),
        "cancel" => cancel_all(),
        "stopwatch_start" => stopwatch_start(),
        "stopwatch_stop" => stopwatch_stop(),
        "summary" => summary_speech(now, &super::pc::last_notes_from(&super::pc::notes_path(), 3)),
        other => return Err(ActionError::Failed(format!("unknown clock query: {}", other))),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::NaiveDate;

    fn at(h: u32, m: u32) -> NaiveDateTime {
        NaiveDate::from_ymd_opt(2026, 9, 24).unwrap().and_hms_opt(h, m, 0).unwrap()
    }

    #[test]
    fn the_daily_summary_has_the_day_time_timers_and_notes() {
        let now = NaiveDate::from_ymd_opt(2026, 10, 10).unwrap().and_hms_opt(9, 5, 0).unwrap();
        let s = summary_speech(now, &["купить хлеб".into()]);
        assert!(s.starts_with("Сегодня суббота, десятое октября. Сейчас"), "{}", s);
        assert!(s.ends_with("Последние заметки: купить хлеб."), "{}", s);
        assert!(summary_speech(now, &[]).ends_with("Заметок нет."));
    }

    #[test]
    fn numbers_are_spoken_in_russian() {
        assert_eq!(words(0, false), "ноль");
        assert_eq!(words(21, false), "двадцать один");
        assert_eq!(words(42, true), "сорок две");
        assert_eq!(words(115, false), "сто пятнадцать");
        assert_eq!(plural(1, "минута", "минуты", "минут"), "минута");
        assert_eq!(plural(3, "минута", "минуты", "минут"), "минуты");
        assert_eq!(plural(11, "минута", "минуты", "минут"), "минут");
        assert_eq!(plural(22, "минута", "минуты", "минут"), "минуты");
    }

    #[test]
    fn time_and_date_speech() {
        assert_eq!(now_speech(at(19, 42)), "Сейчас девятнадцать часов сорок две минуты.");
        assert_eq!(now_speech(at(21, 1)), "Сейчас двадцать один час одна минута.");
        assert_eq!(now_speech(at(7, 0)), "Сейчас ровно семь часов.");
        assert_eq!(date_speech(at(12, 0)), "Сегодня четверг, двадцать четвёртое сентября.");
        assert_eq!(duration_words(5400), "один час тридцать минут");
        assert_eq!(duration_words(45), "сорок пять секунд");
        assert_eq!(duration_words(0), "ноль секунд");
    }

    #[test]
    fn timers_parse_durations() {
        let now = at(12, 0);
        let p = |s: &str| parse_request(Kind::Timer, s, now).map(|r| r.0);
        assert_eq!(p("поставь таймер на пять минут"), Ok(300));
        assert_eq!(p("таймер на двадцать пять минут"), Ok(1500));
        assert_eq!(p("таймер на полчаса"), Ok(1800));
        assert_eq!(p("таймер на полторы минуты"), Ok(90));
        assert_eq!(p("таймер на час тридцать минут"), Ok(5400));
        assert_eq!(p("таймер на 10 секунд"), Ok(10));
        assert_eq!(p("таймер на минуту"), Ok(60));
        assert_eq!(p("таймер на пять"), Ok(300));
        assert_eq!(p("таймер на пять пожалуйста"), Ok(300));
        assert_eq!(p("таймер на пять сэр"), Ok(300));
        assert_eq!(p("таймер на пять минут пожалуйста"), Ok(300));
        assert_eq!(p("таймер 1 на пять минут"), Ok(300));
        assert_eq!(p("таймер на пять пожалуйста часть"), Ok(300));
        assert_eq!(p("таймер на пять секунд"), Ok(5));
        assert_eq!(p("таймер на минутку"), Ok(60));
        assert_eq!(p("таймер на двенадцать минут"), Ok(720));
        assert_eq!(p("таймер на одиннадцать секунд"), Ok(11));
        assert_eq!(p("таймер на шестнадцать"), Ok(960));
        // "сто" alone used to swallow the following tens and leave only "двадцать минут"
        assert_eq!(p("таймер на сто двадцать минут"), Ok(7200));
        assert_eq!(p("таймер на сто пять минут"), Ok(6300));
        assert_eq!(p("таймер на двести минут"), Ok(12000));
        assert!(matches!(p("поставь таймер"), Err(ActionError::NotFound(_))));
    }

    #[test]
    fn alarms_parse_clock_times() {
        let now = at(19, 42);
        let p = |s: &str| parse_request(Kind::Alarm, s, now).map(|r| r.0);
        // tomorrow morning
        assert_eq!(p("разбуди меня в семь утра"), Ok(seconds_until(now, 7, 0)));
        assert_eq!(seconds_until(now, 7, 0), (11 * 60 + 18) * 60);
        assert_eq!(p("будильник на 7 30"), Ok(seconds_until(now, 7, 30)));
        assert_eq!(p("будильник на восемь вечера"), Ok(18 * 60));
        assert_eq!(p("будильник через 20 минут"), Ok(1200));
        assert_eq!(p("разбуди в двенадцать ночи"), Ok(seconds_until(now, 0, 0)));
        assert_eq!(p("разбуди в двенадцать утра"), Ok(seconds_until(now, 0, 0)));
        assert_eq!(p("разбуди в двенадцать дня"), Ok(seconds_until(now, 12, 0)));
        // 12 вечера is midnight, not noon: 12 + 12 hours wraps
        assert_eq!(p("разбуди в двенадцать вечера"), Ok(seconds_until(now, 0, 0)));
        assert_eq!(p("разбуди в полночь"), Ok(seconds_until(now, 0, 0)));
        assert_eq!(p("разбуди в полдень"), Ok(seconds_until(now, 12, 0)));
        assert_eq!(p("будильник на одиннадцать вечера"), Ok(seconds_until(now, 23, 0)));
        // 20 is the only valid hour that is also a round ten: "20:05" must not become 25 minutes
        assert_eq!(p("разбуди в 20:05"), Ok(seconds_until(now, 20, 5)));
        assert_eq!(p("разбуди в 20.05"), Ok(seconds_until(now, 20, 5)));
        assert_eq!(p("поставь будильник на 20:05"), Ok(seconds_until(now, 20, 5)));
        assert_eq!(p("разбуди в двадцать ноль пять"), Ok(seconds_until(now, 20, 5)));
        assert_eq!(p("разбуди в одиннадцать ноль пять"), Ok(seconds_until(now, 11, 5)));
        assert_eq!(p("разбуди в шестнадцать ноль пять"), Ok(seconds_until(now, 16, 5)));
        assert_eq!(p("будильник на 8:05 вечера"), Ok(seconds_until(now, 20, 5)));
        assert_eq!(p("будильник на восемь ноль пять вечера"), Ok(seconds_until(now, 20, 5)));
        assert_eq!(p("будильник на 7:30"), Ok(seconds_until(now, 7, 30)));
        assert_eq!(p("разбуди в семь часиков вечера"), Ok(seconds_until(now, 19, 0)));
        assert_eq!(p("разбуди в два часочка дня"), Ok(seconds_until(now, 14, 0)));
        assert_eq!(p("разбуди в два часка дня"), Ok(seconds_until(now, 14, 0)));
        assert_eq!(p("будильник на две минуточки"), Ok(120));
        assert!(matches!(p("разбуди в 20.05.2026"), Err(ActionError::NotFound(_))));
        assert!(matches!(p("разбуди в 20.05.26"), Err(ActionError::NotFound(_))));
        assert!(matches!(p("разбуди в 20.01.26"), Err(ActionError::NotFound(_))));
        assert_eq!(p("разбуди в 8:00 5"), Ok(seconds_until(now, 8, 0)));
    }

    #[test]
    fn reminders_keep_their_text() {
        let now = at(12, 0);
        assert_eq!(
            parse_request(Kind::Reminder, "напомни через 20 минут выключить духовку", now),
            Ok((1200, "выключить духовку".into()))
        );
        assert_eq!(
            parse_request(Kind::Reminder, "напомни через пять пожалуйста позвонить маме", now),
            Ok((300, "позвонить маме".into()))
        );
        assert_eq!(
            parse_request(Kind::Reminder, "напомни через пять пожалуйста секретарю позвонить", now),
            Ok((300, "секретарю позвонить".into()))
        );
        assert_eq!(
            parse_request(Kind::Reminder, "напомни через пять сэр позвонить маме", now),
            Ok((300, "позвонить маме".into()))
        );
        assert!(matches!(parse_request(Kind::Reminder, "напомни через пять сэр", now), Err(ActionError::NotFound(_))));
        assert_eq!(
            parse_request(Kind::Reminder, "напомни мне в 15 часов что нужно позвонить маме", now),
            Ok((3 * 3600, "позвонить маме".into()))
        );
        assert!(matches!(parse_request(Kind::Reminder, "напомни через час", now), Err(ActionError::NotFound(_))));
        assert!(matches!(parse_request(Kind::Timer, "таймер на 200 часов", now), Err(ActionError::Denied(_))));
    }

    #[test]
    fn clock_reminders_do_not_drop_words_that_resemble_time_units() {
        let now = at(8, 0);
        assert_eq!(
            parse_request(Kind::Reminder, "напомни в девять часть доклада проверить", now),
            Ok((3600, "часть доклада проверить".into()))
        );
        assert_eq!(
            parse_request(Kind::Reminder, "напомни в 09:05 минусы проекта записать", now),
            Ok((3900, "минусы проекта записать".into()))
        );
        assert_eq!(
            parse_request(Kind::Reminder, "напомни через пять минут часики забрать из ремонта", now),
            Ok((300, "часики забрать из ремонта".into()))
        );
    }

    #[test]
    fn reminder_body_cannot_reschedule_the_trigger() {
        let now = at(8, 0);
        for (request, label) in [
            ("напомни в девять выйти через пять минут", "выйти через 5 минут"),
            ("напомни в девять купить билеты на завтра", "купить билеты на завтра"),
            ("напомни в 09:00 что завтра встреча", "завтра встреча"),
        ] {
            assert_eq!(parse_request(Kind::Reminder, request, now), Ok((3600, label.into())), "{request}");
        }
        assert_eq!(parse_request(Kind::Reminder, "напомни через час позвонить в 10", now),
            Ok((3600, "позвонить в 10".into())));
        assert_eq!(parse_request(Kind::Reminder, "напомни в девять завтра позвонить", now),
            Ok((25 * 3600, "позвонить".into())));
    }

    #[test]
    fn tomorrow_moves_a_clock_time_by_a_day() {
        let now = at(8, 0);
        assert_eq!(parse_request(Kind::Reminder, "напомни в 9 позвонить", now), Ok((3600, "позвонить".into())));
        assert_eq!(parse_request(Kind::Reminder, "напомни завтра в 9 позвонить", now), Ok((25 * 3600, "позвонить".into())));
        assert_eq!(parse_request(Kind::Reminder, "напомни в полдень позвонить", now), Ok((4 * 3600, "позвонить".into())));
        assert_eq!(parse_request(Kind::Reminder, "напомни завтра в полдень позвонить", now), Ok((28 * 3600, "позвонить".into())));
        assert_eq!(parse_request(Kind::Reminder, "напомни в 20:05 позвонить", now), Ok((12 * 3600 + 5 * 60, "позвонить".into())));
        assert_eq!(parse_request(Kind::Reminder, "напомни в одиннадцать ноль пять позвонить", now), Ok((3 * 3600 + 5 * 60, "позвонить".into())));
        assert!(matches!(parse_request(Kind::Reminder, "напомни на 20.05.26 позвонить", now), Err(ActionError::NotFound(_))));
        // 7:00 has passed today, so it is tomorrow either way
        assert_eq!(parse_request(Kind::Alarm, "разбуди завтра в 7", now).map(|r| r.0), Ok(23 * 3600));
    }

    #[test]
    fn long_missed_timers_are_dropped() {
        let e = |due| Entry { due, kind: Kind::Timer, text: String::new(), seconds: 60 };
        let mut timers = vec![e(1000), e(400), e(2000), e(-5000)];
        let (fire, stale) = take_due(&mut timers, 1000);
        assert_eq!(fire, vec![e(1000), e(400)]);
        assert_eq!(stale, vec![e(-5000)]);
        assert_eq!(timers, vec![e(2000)]);
        let mut corrupt = vec![e(i64::MIN)];
        assert!(take_due(&mut corrupt, 1000).0.is_empty());
    }

    #[test]
    fn huge_spoken_durations_are_denied_without_overflow() {
        for phrase in ["таймер на 18446744073709551615 часов", "таймер на 18446744073709551615", "таймер на 18446744073709551615 секунд 10 минут"] {
            assert!(matches!(parse_request(Kind::Timer, phrase, at(12, 0)), Err(ActionError::Denied(_))));
        }
    }

    #[test]
    fn announcements_address_the_user() {
        let e = Entry { due: 0, kind: Kind::Timer, text: String::new(), seconds: 300 };
        assert_eq!(announcement(&e, "мисс"), "Мисс, время вышло: таймер на пять минут.");
        let r = Entry { due: 0, kind: Kind::Reminder, text: "позвонить маме".into(), seconds: 60 };
        assert_eq!(announcement(&r, "сэр"), "Сэр, напоминаю: позвонить маме.");
    }
}

use std::collections::HashMap;
use std::time::{SystemTime, UNIX_EPOCH};

pub fn now_epoch() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

fn civil_from_days(days: i64) -> (i64, u32, u32) {
    let z = days + 719468;
    let era = if z >= 0 { z } else { z - 146096 } / 146097;
    let doe = z - era * 146097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let month = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (if month <= 2 { y + 1 } else { y }, month, day)
}
fn days_from_civil(year: i64, month: u32, day: u32) -> i64 {
    let year = year - if month <= 2 { 1 } else { 0 };
    let era = if year >= 0 { year } else { year - 399 } / 400;
    let yoe = year - era * 400;
    let month_index = i64::from(if month > 2 { month - 3 } else { month + 9 });
    let doy = (153 * month_index + 2) / 5 + i64::from(day) - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146097 + doe - 719468
}

pub fn parse_iso(value: &str) -> Option<i64> {
    let value = value.trim();
    if value.len() < 19 {
        return None;
    }
    let year: i64 = value.get(0..4)?.parse().ok()?;
    let month: u32 = value.get(5..7)?.parse().ok()?;
    let day: u32 = value.get(8..10)?.parse().ok()?;
    let hour: i64 = value.get(11..13)?.parse().ok()?;
    let minute: i64 = value.get(14..16)?.parse().ok()?;
    let second: i64 = value.get(17..19)?.parse().ok()?;
    Some(days_from_civil(year, month, day) * 86400 + hour * 3600 + minute * 60 + second)
}

pub fn format_iso(epoch: i64) -> String {
    let days = epoch.div_euclid(86400);
    let rem = epoch.rem_euclid(86400);
    let (year, month, day) = civil_from_days(days);
    format!(
        "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}Z",
        year,
        month,
        day,
        rem / 3600,
        (rem % 3600) / 60,
        rem % 60
    )
}

pub fn percent_encode(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for byte in value.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(byte as char)
            }
            _ => out.push_str(&format!("%{byte:02X}")),
        }
    }
    out
}

pub fn percent_decode(value: &str) -> String {
    let bytes = value.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        match bytes[index] {
            b'%' if index + 2 < bytes.len() => {
                let high = (bytes[index + 1] as char).to_digit(16);
                let low = (bytes[index + 2] as char).to_digit(16);
                match (high, low) {
                    (Some(high), Some(low)) => {
                        out.push((high * 16 + low) as u8);
                        index += 3;
                    }
                    _ => {
                        out.push(b'%');
                        index += 1;
                    }
                }
            }
            b'+' => {
                out.push(b' ');
                index += 1;
            }
            byte => {
                out.push(byte);
                index += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

pub fn parse_query(query: &str) -> HashMap<String, String> {
    query
        .split('&')
        .filter(|pair| !pair.is_empty())
        .map(|pair| {
            let (key, value) = pair.split_once('=').unwrap_or((pair, ""));
            (percent_decode(key), percent_decode(value))
        })
        .collect()
}

pub fn fnv1a_hex(value: &str) -> String {
    let mut hash: u64 = 0xcbf29ce484222325;
    for byte in value.bytes() {
        hash ^= byte as u64;
        hash = hash.wrapping_mul(0x100000001b3);
    }
    format!("{hash:016x}")
}

pub fn normalize_guid(value: &str) -> String {
    let hex: String = value
        .chars()
        .filter(|c| c.is_ascii_hexdigit())
        .flat_map(|c| c.to_lowercase())
        .collect();
    if hex.len() == 32 {
        format!(
            "{}-{}-{}-{}-{}",
            &hex[0..8],
            &hex[8..12],
            &hex[12..16],
            &hex[16..20],
            &hex[20..32]
        )
    } else {
        value.trim().to_lowercase()
    }
}

pub fn normalize_title(value: &str) -> String {
    value
        .chars()
        .filter(|c| c.is_alphanumeric())
        .flat_map(|c| c.to_lowercase())
        .collect()
}

pub fn file_name(path: &str) -> &str {
    path.rsplit(['/', '\\']).next().unwrap_or(path)
}

pub fn parse_episode_coords(text: &str) -> Option<(i32, i32)> {
    let bytes = text.as_bytes();
    let digits = |mut start: usize| -> (usize, Option<i32>) {
        let begin = start;
        while start < bytes.len() && bytes[start].is_ascii_digit() {
            start += 1;
        }
        let parsed = if start > begin {
            text[begin..start].parse::<i32>().ok()
        } else {
            None
        };
        (start, parsed)
    };
    for index in 0..bytes.len() {
        if matches!(bytes[index], b's' | b'S') && index + 3 < bytes.len() {
            let (after_season, season) = digits(index + 1);
            if let Some(season) = season {
                if after_season < bytes.len() && matches!(bytes[after_season], b'e' | b'E') {
                    let (_, episode) = digits(after_season + 1);
                    if let Some(episode) = episode {
                        return Some((season, episode));
                    }
                }
            }
        }
        if matches!(bytes[index], b'x' | b'X') && index > 0 && index + 1 < bytes.len() {
            let mut start = index;
            while start > 0 && bytes[start - 1].is_ascii_digit() {
                start -= 1;
            }
            let season = if start < index {
                text[start..index].parse::<i32>().ok()
            } else {
                None
            };
            let (after, episode) = digits(index + 1);
            if after > index + 1 {
                if let (Some(season), Some(episode)) = (season, episode) {
                    return Some((season, episode));
                }
            }
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn iso_format() {
        let stamp = format_iso(1_700_000_000);
        assert_eq!(stamp, "2023-11-14T22:13:20Z");
    }

    #[test]
    fn episode_coordinates() {
        assert_eq!(parse_episode_coords("Show.S01E02.mkv"), Some((1, 2)));
        assert_eq!(parse_episode_coords("Anime - 1x03.mp4"), Some((1, 3)));
        assert_eq!(parse_episode_coords("Show.s00e05.mkv"), Some((0, 5)));
        assert_eq!(parse_episode_coords("Show.mkv"), None);
    }

    #[test]
    fn guid_normalization() {
        assert_eq!(
            normalize_guid("CD932F1FECA1455C9DD9BBCAE53BE6A8"),
            "cd932f1f-eca1-455c-9dd9-bbcae53be6a8"
        );
    }

    #[test]
    fn query_round_trip() {
        let parsed = parse_query("a=hello%20world&b=1");
        assert_eq!(parsed.get("a").map(String::as_str), Some("hello world"));
        assert_eq!(percent_encode("a b"), "a%20b");
    }
    #[test]
    fn parse_iso_round_trips_format() {
        let stamp = format_iso(1_700_000_000);
        assert_eq!(parse_iso(&stamp), Some(1_700_000_000));
        assert_eq!(parse_iso("2023-11-14T22:13:20Z"), Some(1_700_000_000));
        assert_eq!(parse_iso("bad"), None);
    }
}

//! Time zones for the date functions: a zone name in, offsets, daylight saving time, names and local times out.
//!
//! With the `timezones` feature a region name (`America/New_York`) follows the IANA tz database, so the offset
//! depends on the instant. Without it only UTC, `GMT`, offsets and the few regions of the fixed table work,
//! each with one offset all year. The names BoxLang prints (`EST`, `JT`) come from [`zone_names`](super::zone_names).

use chrono::{DateTime, Datelike, FixedOffset, NaiveDateTime, Offset, TimeZone, Utc};

use super::zone_names::{ZoneNames, ZONE_NAMES};

/// A time zone that can say what the clock shows at an instant.
#[derive(Debug, Clone)]
pub(super) struct Zone {
    /// The name as the program wrote it, trimmed.
    id: String,
    kind: Kind,
}

/// Where the offsets of a zone come from.
#[derive(Debug, Clone)]
enum Kind {
    /// One offset all year: `UTC`, `+05:30`, or a region without a tz database.
    Fixed(FixedOffset),
    /// A region of the tz database.
    #[cfg(feature = "timezones")]
    Region(chrono_tz::Tz),
}

/// The ids Java maps to another zone (`ZoneId.SHORT_IDS`), which BoxLang follows. `EST`, `MST` and `HST` are fixed
/// offsets there, so they are not listed here: the fixed table has them.
const SHORT_IDS: &[(&str, &str)] = &[
    ("PST", "America/Los_Angeles"),
    ("CST", "America/Chicago"),
    ("ECT", "Europe/Paris"),
    ("IST", "Asia/Kolkata"),
    ("JST", "Asia/Tokyo"),
    ("AET", "Australia/Sydney"),
    ("BST", "Asia/Dhaka"),
    ("CTT", "Asia/Shanghai"),
    ("EAT", "Africa/Addis_Ababa"),
    ("PNT", "America/Phoenix"),
];

/// `EST`, `MST` and `HST` are fixed offsets in Java (`ZoneId.SHORT_IDS`), spelled as the JVM prints them.
const FIXED_SHORT_IDS: &[(&str, &str, i32)] = &[("EST", "-05:00", -5 * 3600), ("MST", "-07:00", -7 * 3600), ("HST", "-10:00", -10 * 3600)];

impl Zone {
    /// The zone a name stands for, `None` when it names no zone this build knows. `UTC`, `GMT`, `Z`, `UTC+2`
    /// and `+05:30` are offsets; anything else is looked up in the tz database, ignoring case.
    pub(super) fn resolve(name: &str) -> Option<Zone> {
        let name = name.trim();
        if let Some((_, id, seconds)) = FIXED_SHORT_IDS.iter().find(|(short, ..)| short.eq_ignore_ascii_case(name)) {
            return FixedOffset::east_opt(*seconds).map(|offset| Zone { id: (*id).to_string(), kind: Kind::Fixed(offset) });
        }
        let id = name.to_string();
        let aliased = SHORT_IDS.iter().find(|(short, _)| short.eq_ignore_ascii_case(name)).map_or(name, |(_, region)| region);
        #[cfg(feature = "timezones")]
        if let Some(region) = region_by_name(aliased) {
            return Some(Zone { id: region.name().to_string(), kind: Kind::Region(region) });
        }
        #[cfg(not(feature = "timezones"))]
        let _ = aliased;
        super::parse_timezone_offset(Some(&name.to_ascii_lowercase())).map(|offset| Zone { id, kind: Kind::Fixed(offset) })
    }

    /// The name of the zone as the tz database spells it, or as the program wrote it.
    pub(super) fn id(&self) -> &str {
        &self.id
    }

    /// The offset from UTC the clocks of the zone have at `instant`.
    pub(super) fn offset_at(&self, instant: DateTime<Utc>) -> FixedOffset {
        match &self.kind {
            Kind::Fixed(offset) => *offset,
            #[cfg(feature = "timezones")]
            Kind::Region(region) => region.offset_from_utc_datetime(&instant.naive_utc()).fix(),
        }
    }

    /// Whether the zone is on daylight saving time at `instant`: its offset is more than the smallest one of the year.
    /// The tz database models Ireland the other way round (winter is "negative" daylight saving time), so its own
    /// flag is not used.
    pub(super) fn is_dst_at(&self, instant: DateTime<Utc>) -> bool {
        self.offset_at(instant).local_minus_utc() > self.standard_offset_at(instant)
    }

    /// The short name `z` formats at `instant` (`EST`, `JST`, `CEST`). `None` for a zone that is only an offset.
    pub(super) fn short_name_at(&self, instant: DateTime<Utc>) -> Option<String> {
        if let Some(names) = names_of(&self.id) {
            return Some((if self.is_dst_at(instant) { names.daylight } else { names.standard }).to_string());
        }
        match &self.kind {
            Kind::Fixed(_) => None,
            #[cfg(feature = "timezones")]
            Kind::Region(region) => {
                use chrono_tz::OffsetName;
                region.offset_from_utc_datetime(&instant.naive_utc()).abbreviation().map(str::to_string)
            }
        }
    }

    /// The generic short name `getTimezone()` returns (`ET`, `JT`), the short name when the JVM has no other.
    pub(super) fn generic_short_name(&self) -> String {
        names_of(&self.id).map_or_else(|| self.short_name_at(Utc::now()).unwrap_or_else(|| self.id.clone()), |names| names.generic.to_string())
    }

    /// What `getTimezoneInfo()` reports about the zone at `instant`.
    pub(super) fn info_at(&self, instant: DateTime<Utc>) -> ZoneInfo {
        let names = names_of(&self.id);
        let standard_offset = self.standard_offset_at(instant);
        let short = |daylight: bool| {
            names.map_or_else(|| self.short_name_at(instant).unwrap_or_else(|| self.id.clone()), |names| (if daylight { names.info_daylight } else { names.standard }).to_string())
        };
        let long = |daylight: bool| names.map_or_else(|| self.id.clone(), |names| (if daylight { names.long_daylight } else { names.long_standard }).to_string());
        ZoneInfo {
            id: self.id.clone(),
            offset_seconds: standard_offset,
            dst_millis: names.map_or_else(|| i64::from(self.observes_dst()) * 3_600_000, |names| names.dst_millis),
            is_dst: self.is_dst_at(instant),
            short_name: short(false),
            short_name_dst: short(true),
            name: long(false),
            name_dst: long(true),
        }
    }

    /// The offset of the zone without daylight saving time at `instant`, in seconds: the smallest offset of that year.
    fn standard_offset_at(&self, instant: DateTime<Utc>) -> i32 {
        match &self.kind {
            Kind::Fixed(offset) => offset.local_minus_utc(),
            #[cfg(feature = "timezones")]
            Kind::Region(_) => {
                let year = instant.year();
                (1..=12)
                    .filter_map(|month| chrono::NaiveDate::from_ymd_opt(year, month, 15))
                    .map(|day| self.offset_at(day.and_hms_opt(12, 0, 0).expect("noon exists").and_utc()).local_minus_utc())
                    .chain(std::iter::once(self.offset_at(instant).local_minus_utc()))
                    .min()
                    .unwrap_or(0)
            }
        }
    }

    /// Whether the zone has daylight saving time at some time of the year.
    fn observes_dst(&self) -> bool {
        let year_start = Utc::now().format("%Y-01-01T00:00:00Z").to_string().parse::<DateTime<Utc>>().unwrap_or_else(|_| Utc::now());
        (0..12).any(|month| self.is_dst_at(year_start + chrono::Duration::days(month * 30 + 15)))
    }

    /// The instant at which the clocks of the zone show `local`. A time that happens twice (the clocks go back)
    /// is the earlier one, and a time that does not happen (the clocks jump forward) moves ahead by the jump,
    /// as `java.time` does.
    pub(super) fn local_to_utc(&self, local: NaiveDateTime) -> DateTime<Utc> {
        match &self.kind {
            Kind::Fixed(offset) => (local - chrono::Duration::seconds(i64::from(offset.local_minus_utc()))).and_utc(),
            #[cfg(feature = "timezones")]
            Kind::Region(region) => match region.from_local_datetime(&local) {
                chrono::LocalResult::Single(found) => found.with_timezone(&Utc),
                chrono::LocalResult::Ambiguous(earlier, _) => earlier.with_timezone(&Utc),
                chrono::LocalResult::None => {
                    // The offset in force just before the jump.
                    let before = region.offset_from_utc_datetime(&(local - chrono::Duration::days(1))).fix();
                    (local - chrono::Duration::seconds(i64::from(before.local_minus_utc()))).and_utc()
                }
            },
        }
    }
}

/// What `getTimezoneInfo()` reports about a zone at an instant.
#[derive(Debug, Clone)]
pub(super) struct ZoneInfo {
    /// The zone id.
    pub(super) id: String,
    /// The offset in standard time, in seconds, east of UTC positive.
    pub(super) offset_seconds: i32,
    /// The daylight saving shift in milliseconds, 0 when the zone has no daylight saving time.
    pub(super) dst_millis: i64,
    /// Whether daylight saving time is on.
    pub(super) is_dst: bool,
    /// The short name in standard time.
    pub(super) short_name: String,
    /// The short name in daylight saving time.
    pub(super) short_name_dst: String,
    /// The long name in standard time.
    pub(super) name: String,
    /// The long name in daylight saving time.
    pub(super) name_dst: String,
}

/// The recorded names of a zone id, ignoring case.
fn names_of(id: &str) -> Option<&'static ZoneNames> {
    ZONE_NAMES.iter().find(|names| names.id.eq_ignore_ascii_case(id))
}

/// The tz database region a name spells, ignoring case.
#[cfg(feature = "timezones")]
fn region_by_name(name: &str) -> Option<chrono_tz::Tz> {
    use std::{collections::HashMap, sync::OnceLock};
    static REGIONS: OnceLock<HashMap<String, chrono_tz::Tz>> = OnceLock::new();
    REGIONS
        .get_or_init(|| chrono_tz::TZ_VARIANTS.iter().map(|region| (region.name().to_ascii_lowercase(), *region)).collect())
        .get(&name.to_ascii_lowercase())
        .copied()
}

#[cfg(all(test, feature = "timezones"))]
mod tests {
    use super::*;
    use chrono::NaiveDate;

    /// A UTC instant.
    fn utc(year: i32, month: u32, day: u32, hour: u32) -> DateTime<Utc> {
        NaiveDate::from_ymd_opt(year, month, day).unwrap().and_hms_opt(hour, 0, 0).unwrap().and_utc()
    }

    #[test]
    fn names_and_offsets_follow_daylight_saving_time() {
        let new_york = Zone::resolve("america/new_york").unwrap();
        assert_eq!(new_york.id(), "America/New_York");
        assert_eq!(new_york.short_name_at(utc(2026, 1, 15, 12)).as_deref(), Some("EST"));
        assert_eq!(new_york.short_name_at(utc(2026, 7, 15, 12)).as_deref(), Some("EDT"));
        assert_eq!(new_york.offset_at(utc(2026, 7, 15, 12)).local_minus_utc(), -4 * 3600);
        assert_eq!(new_york.generic_short_name(), "ET");
        assert_eq!(Zone::resolve("Asia/Tokyo").unwrap().generic_short_name(), "JT");
    }

    #[test]
    fn a_local_time_is_read_in_the_zone() {
        let tokyo = Zone::resolve("Asia/Tokyo").unwrap();
        let local = NaiveDate::from_ymd_opt(2026, 7, 2).unwrap().and_hms_opt(3, 4, 5).unwrap();
        assert_eq!(tokyo.local_to_utc(local), utc(2026, 7, 1, 18) + chrono::Duration::minutes(4) + chrono::Duration::seconds(5));
        // The clocks of New York jump from 02:00 to 03:00 on 8 March 2026: 02:30 does not exist.
        let new_york = Zone::resolve("America/New_York").unwrap();
        let gap = NaiveDate::from_ymd_opt(2026, 3, 8).unwrap().and_hms_opt(2, 30, 0).unwrap();
        assert_eq!(new_york.local_to_utc(gap), utc(2026, 3, 8, 7) + chrono::Duration::minutes(30));
    }

    #[test]
    fn short_ids_and_offsets() {
        assert_eq!(Zone::resolve("PST").unwrap().id(), "America/Los_Angeles");
        assert_eq!(Zone::resolve("+05:30").unwrap().offset_at(utc(2026, 1, 1, 0)).local_minus_utc(), 19800);
        assert!(Zone::resolve("Bogus/Zone").is_none() || Zone::resolve("Bogus/Zone").unwrap().offset_at(utc(2026, 1, 1, 0)).local_minus_utc() == 0);
    }
}

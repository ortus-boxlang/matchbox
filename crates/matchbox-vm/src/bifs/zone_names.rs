//! How the JVM names the time zones people use, recorded from BoxLang 1.20.1: the generic short name
//! `getTimezone()` returns (`ET`, `JT`), the short names `z` formats for standard and daylight saving time
//! (`EST`, `EDT`) and the long names and the daylight saving shift `getTimezoneInfo()` returns.
//!
//! The JVM takes them from CLDR, and the tz database only has numeric abbreviations for some zones (`-03` for
//! `America/Sao_Paulo`, where the JVM says `BRT`). A zone that is not listed uses the abbreviation of the tz database.

/// The names of one time zone.
pub(super) struct ZoneNames {
    /// The zone id.
    pub(super) id: &'static str,
    /// What `getTimezone()` returns (`ET`).
    pub(super) generic: &'static str,
    /// The short name in standard time (`EST`).
    pub(super) standard: &'static str,
    /// The short name in daylight saving time (`EDT`).
    pub(super) daylight: &'static str,
    /// The long name in standard time (`Eastern Standard Time`).
    pub(super) long_standard: &'static str,
    /// The long name in daylight saving time (`Eastern Daylight Time`).
    pub(super) long_daylight: &'static str,
    /// The daylight saving shift in milliseconds, 0 for a zone that has none.
    pub(super) dst_millis: i64,
    /// The short name `getTimezoneInfo()` gives for daylight saving time, which for a zone without it is not the one
    /// `z` formats (`JDT` for `Asia/Tokyo`).
    pub(super) info_daylight: &'static str,
}

/// The recorded zones.
pub(super) const ZONE_NAMES: &[ZoneNames] = &[
    ZoneNames { id: "UTC", generic: "UTC", standard: "UTC", daylight: "UTC", long_standard: "Coordinated Universal Time", long_daylight: "Coordinated Universal Time", dst_millis: 0, info_daylight: "UTC" },
    ZoneNames { id: "GMT", generic: "GMT", standard: "GMT", daylight: "GMT", long_standard: "Greenwich Mean Time", long_daylight: "Greenwich Mean Time", dst_millis: 0, info_daylight: "GMT" },
    ZoneNames { id: "Etc/UTC", generic: "UTC", standard: "UTC", daylight: "UTC", long_standard: "Coordinated Universal Time", long_daylight: "Coordinated Universal Time", dst_millis: 0, info_daylight: "UTC" },
    ZoneNames { id: "America/New_York", generic: "ET", standard: "EST", daylight: "EDT", long_standard: "Eastern Standard Time", long_daylight: "Eastern Daylight Time", dst_millis: 3600000, info_daylight: "EDT" },
    ZoneNames { id: "America/Chicago", generic: "CT", standard: "CST", daylight: "CDT", long_standard: "Central Standard Time", long_daylight: "Central Daylight Time", dst_millis: 3600000, info_daylight: "CDT" },
    ZoneNames { id: "America/Denver", generic: "MT", standard: "MST", daylight: "MDT", long_standard: "Mountain Standard Time", long_daylight: "Mountain Daylight Time", dst_millis: 3600000, info_daylight: "MDT" },
    ZoneNames { id: "America/Phoenix", generic: "MT", standard: "MST", daylight: "MST", long_standard: "Mountain Standard Time", long_daylight: "Mountain Daylight Time", dst_millis: 0, info_daylight: "MDT" },
    ZoneNames { id: "America/Los_Angeles", generic: "PT", standard: "PST", daylight: "PDT", long_standard: "Pacific Standard Time", long_daylight: "Pacific Daylight Time", dst_millis: 3600000, info_daylight: "PDT" },
    ZoneNames { id: "America/Anchorage", generic: "AKT", standard: "AKST", daylight: "AKDT", long_standard: "Alaska Standard Time", long_daylight: "Alaska Daylight Time", dst_millis: 3600000, info_daylight: "AKDT" },
    ZoneNames { id: "Pacific/Honolulu", generic: "HST", standard: "HST", daylight: "HST", long_standard: "Hawaii-Aleutian Standard Time", long_daylight: "Hawaii-Aleutian Daylight Time", dst_millis: 0, info_daylight: "HDT" },
    ZoneNames { id: "America/Toronto", generic: "ET", standard: "EST", daylight: "EDT", long_standard: "Eastern Standard Time", long_daylight: "Eastern Daylight Time", dst_millis: 3600000, info_daylight: "EDT" },
    ZoneNames { id: "America/Vancouver", generic: "PT", standard: "PST", daylight: "PDT", long_standard: "Pacific Standard Time", long_daylight: "Pacific Daylight Time", dst_millis: 0, info_daylight: "PDT" },
    ZoneNames { id: "America/Mexico_City", generic: "CT", standard: "CST", daylight: "CST", long_standard: "Central Standard Time", long_daylight: "Central Daylight Time", dst_millis: 0, info_daylight: "CDT" },
    ZoneNames { id: "America/Bogota", generic: "COT", standard: "COT", daylight: "COT", long_standard: "Colombia Standard Time", long_daylight: "Colombia Summer Time", dst_millis: 0, info_daylight: "COST" },
    ZoneNames { id: "America/Lima", generic: "PET", standard: "PET", daylight: "PET", long_standard: "Peru Standard Time", long_daylight: "Peru Summer Time", dst_millis: 0, info_daylight: "PEST" },
    ZoneNames { id: "America/Santiago", generic: "CLT", standard: "CLT", daylight: "CLST", long_standard: "Chile Standard Time", long_daylight: "Chile Summer Time", dst_millis: 3600000, info_daylight: "CLST" },
    ZoneNames { id: "America/Argentina/Buenos_Aires", generic: "ART", standard: "ART", daylight: "ART", long_standard: "Argentina Standard Time", long_daylight: "Argentina Summer Time", dst_millis: 0, info_daylight: "ARST" },
    ZoneNames { id: "America/Sao_Paulo", generic: "BRT", standard: "BRT", daylight: "BRT", long_standard: "Brasilia Standard Time", long_daylight: "Brasilia Summer Time", dst_millis: 0, info_daylight: "BRST" },
    ZoneNames { id: "America/Halifax", generic: "AT", standard: "AST", daylight: "ADT", long_standard: "Atlantic Standard Time", long_daylight: "Atlantic Daylight Time", dst_millis: 3600000, info_daylight: "ADT" },
    ZoneNames { id: "America/St_Johns", generic: "NT", standard: "NST", daylight: "NDT", long_standard: "Newfoundland Standard Time", long_daylight: "Newfoundland Daylight Time", dst_millis: 3600000, info_daylight: "NDT" },
    ZoneNames { id: "Atlantic/Reykjavik", generic: "GMT", standard: "GMT", daylight: "GMT", long_standard: "Greenwich Mean Time", long_daylight: "Greenwich Mean Time", dst_millis: 0, info_daylight: "GMT" },
    ZoneNames { id: "Europe/London", generic: "BT", standard: "GMT", daylight: "BST", long_standard: "Greenwich Mean Time", long_daylight: "British Summer Time", dst_millis: 3600000, info_daylight: "BST" },
    ZoneNames { id: "Europe/Dublin", generic: "IT", standard: "GMT", daylight: "IST", long_standard: "Greenwich Mean Time", long_daylight: "Irish Standard Time", dst_millis: 3600000, info_daylight: "IST" },
    ZoneNames { id: "Europe/Lisbon", generic: "WET", standard: "WET", daylight: "WEST", long_standard: "Western European Standard Time", long_daylight: "Western European Summer Time", dst_millis: 3600000, info_daylight: "WEST" },
    ZoneNames { id: "Europe/Madrid", generic: "CET", standard: "CET", daylight: "CEST", long_standard: "Central European Standard Time", long_daylight: "Central European Summer Time", dst_millis: 3600000, info_daylight: "CEST" },
    ZoneNames { id: "Europe/Paris", generic: "CET", standard: "CET", daylight: "CEST", long_standard: "Central European Standard Time", long_daylight: "Central European Summer Time", dst_millis: 3600000, info_daylight: "CEST" },
    ZoneNames { id: "Europe/Berlin", generic: "CET", standard: "CET", daylight: "CEST", long_standard: "Central European Standard Time", long_daylight: "Central European Summer Time", dst_millis: 3600000, info_daylight: "CEST" },
    ZoneNames { id: "Europe/Zurich", generic: "CET", standard: "CET", daylight: "CEST", long_standard: "Central European Standard Time", long_daylight: "Central European Summer Time", dst_millis: 3600000, info_daylight: "CEST" },
    ZoneNames { id: "Europe/Amsterdam", generic: "CET", standard: "CET", daylight: "CEST", long_standard: "Central European Standard Time", long_daylight: "Central European Summer Time", dst_millis: 3600000, info_daylight: "CEST" },
    ZoneNames { id: "Europe/Rome", generic: "CET", standard: "CET", daylight: "CEST", long_standard: "Central European Standard Time", long_daylight: "Central European Summer Time", dst_millis: 3600000, info_daylight: "CEST" },
    ZoneNames { id: "Europe/Stockholm", generic: "CET", standard: "CET", daylight: "CEST", long_standard: "Central European Standard Time", long_daylight: "Central European Summer Time", dst_millis: 3600000, info_daylight: "CEST" },
    ZoneNames { id: "Europe/Warsaw", generic: "CET", standard: "CET", daylight: "CEST", long_standard: "Central European Standard Time", long_daylight: "Central European Summer Time", dst_millis: 3600000, info_daylight: "CEST" },
    ZoneNames { id: "Europe/Athens", generic: "EET", standard: "EET", daylight: "EEST", long_standard: "Eastern European Standard Time", long_daylight: "Eastern European Summer Time", dst_millis: 3600000, info_daylight: "EEST" },
    ZoneNames { id: "Europe/Helsinki", generic: "EET", standard: "EET", daylight: "EEST", long_standard: "Eastern European Standard Time", long_daylight: "Eastern European Summer Time", dst_millis: 3600000, info_daylight: "EEST" },
    ZoneNames { id: "Europe/Kiev", generic: "EET", standard: "EET", daylight: "EEST", long_standard: "Eastern European Standard Time", long_daylight: "Eastern European Summer Time", dst_millis: 3600000, info_daylight: "EEST" },
    ZoneNames { id: "Europe/Istanbul", generic: "TRT", standard: "TRT", daylight: "TRT", long_standard: "Turkey Time", long_daylight: "Turkey Summer Time", dst_millis: 0, info_daylight: "TRST" },
    ZoneNames { id: "Europe/Moscow", generic: "MT", standard: "MSK", daylight: "MSK", long_standard: "Moscow Standard Time", long_daylight: "Moscow Summer Time", dst_millis: 0, info_daylight: "MSD" },
    ZoneNames { id: "Africa/Cairo", generic: "EET", standard: "EET", daylight: "EEST", long_standard: "Eastern European Standard Time", long_daylight: "Eastern European Summer Time", dst_millis: 3600000, info_daylight: "EEST" },
    ZoneNames { id: "Africa/Johannesburg", generic: "SAT", standard: "SAST", daylight: "SAST", long_standard: "South Africa Standard Time", long_daylight: "South Africa Summer Time", dst_millis: 0, info_daylight: "SAST" },
    ZoneNames { id: "Africa/Lagos", generic: "WAT", standard: "WAT", daylight: "WAT", long_standard: "West Africa Standard Time", long_daylight: "West Africa Summer Time", dst_millis: 0, info_daylight: "WAST" },
    ZoneNames { id: "Africa/Nairobi", generic: "EAT", standard: "EAT", daylight: "EAT", long_standard: "East Africa Time", long_daylight: "Eastern African Summer Time", dst_millis: 0, info_daylight: "EAST" },
    ZoneNames { id: "Asia/Jerusalem", generic: "IT", standard: "IST", daylight: "IDT", long_standard: "Israel Standard Time", long_daylight: "Israel Daylight Time", dst_millis: 3600000, info_daylight: "IDT" },
    ZoneNames { id: "Asia/Dubai", generic: "GT", standard: "GST", daylight: "GST", long_standard: "Gulf Standard Time", long_daylight: "Gulf Daylight Time", dst_millis: 0, info_daylight: "GDT" },
    ZoneNames { id: "Asia/Karachi", generic: "PKT", standard: "PKT", daylight: "PKT", long_standard: "Pakistan Standard Time", long_daylight: "Pakistan Summer Time", dst_millis: 0, info_daylight: "PKST" },
    ZoneNames { id: "Asia/Kolkata", generic: "IT", standard: "IST", daylight: "IST", long_standard: "India Standard Time", long_daylight: "India Daylight Time", dst_millis: 0, info_daylight: "IDT" },
    ZoneNames { id: "Asia/Dhaka", generic: "BDT", standard: "BDT", daylight: "BDT", long_standard: "Bangladesh Standard Time", long_daylight: "Bangladesh Summer Time", dst_millis: 0, info_daylight: "BDST" },
    ZoneNames { id: "Asia/Bangkok", generic: "ICT", standard: "ICT", daylight: "ICT", long_standard: "Indochina Time", long_daylight: "Indochina Summer Time", dst_millis: 0, info_daylight: "ICST" },
    ZoneNames { id: "Asia/Jakarta", generic: "WIB", standard: "WIB", daylight: "WIB", long_standard: "Western Indonesia Time", long_daylight: "West Indonesia Summer Time", dst_millis: 0, info_daylight: "WIST" },
    ZoneNames { id: "Asia/Shanghai", generic: "CT", standard: "CST", daylight: "CST", long_standard: "China Standard Time", long_daylight: "China Daylight Time", dst_millis: 0, info_daylight: "CDT" },
    ZoneNames { id: "Asia/Hong_Kong", generic: "HKT", standard: "HKT", daylight: "HKT", long_standard: "Hong Kong Standard Time", long_daylight: "Hong Kong Summer Time", dst_millis: 0, info_daylight: "HKST" },
    ZoneNames { id: "Asia/Singapore", generic: "SGT", standard: "SGT", daylight: "SGT", long_standard: "Singapore Standard Time", long_daylight: "Singapore Summer Time", dst_millis: 0, info_daylight: "SGST" },
    ZoneNames { id: "Asia/Manila", generic: "PT", standard: "PST", daylight: "PST", long_standard: "Philippine Standard Time", long_daylight: "Philippine Summer Time", dst_millis: 0, info_daylight: "PDT" },
    ZoneNames { id: "Asia/Seoul", generic: "KT", standard: "KST", daylight: "KST", long_standard: "Korean Standard Time", long_daylight: "Korean Daylight Time", dst_millis: 0, info_daylight: "KDT" },
    ZoneNames { id: "Asia/Tokyo", generic: "JT", standard: "JST", daylight: "JST", long_standard: "Japan Standard Time", long_daylight: "Japan Daylight Time", dst_millis: 0, info_daylight: "JDT" },
    ZoneNames { id: "Australia/Perth", generic: "AWT", standard: "AWST", daylight: "AWST", long_standard: "Australian Western Standard Time", long_daylight: "Australian Western Daylight Time", dst_millis: 0, info_daylight: "AWDT" },
    ZoneNames { id: "Australia/Adelaide", generic: "ACT", standard: "ACST", daylight: "ACDT", long_standard: "Australian Central Standard Time", long_daylight: "Australian Central Daylight Time", dst_millis: 3600000, info_daylight: "ACDT" },
    ZoneNames { id: "Australia/Brisbane", generic: "AET", standard: "AEST", daylight: "AEST", long_standard: "Australian Eastern Standard Time", long_daylight: "Australian Eastern Daylight Time", dst_millis: 0, info_daylight: "AEDT" },
    ZoneNames { id: "Australia/Sydney", generic: "AET", standard: "AEST", daylight: "AEDT", long_standard: "Australian Eastern Standard Time", long_daylight: "Australian Eastern Daylight Time", dst_millis: 3600000, info_daylight: "AEDT" },
    ZoneNames { id: "Pacific/Auckland", generic: "NZT", standard: "NZST", daylight: "NZDT", long_standard: "New Zealand Standard Time", long_daylight: "New Zealand Daylight Time", dst_millis: 3600000, info_daylight: "NZDT" },
    ZoneNames { id: "Pacific/Fiji", generic: "FJT", standard: "FJT", daylight: "FJT", long_standard: "Fiji Standard Time", long_daylight: "Fiji Summer Time", dst_millis: 0, info_daylight: "FJST" },
    ZoneNames { id: "US/Eastern", generic: "ET", standard: "EST", daylight: "EDT", long_standard: "Eastern Standard Time", long_daylight: "Eastern Daylight Time", dst_millis: 3600000, info_daylight: "EDT" },
    ZoneNames { id: "US/Pacific", generic: "PT", standard: "PST", daylight: "PDT", long_standard: "Pacific Standard Time", long_daylight: "Pacific Daylight Time", dst_millis: 3600000, info_daylight: "PDT" },
    ZoneNames { id: "CET", generic: "CET", standard: "CET", daylight: "CEST", long_standard: "Central European Time", long_daylight: "Central European Summer Time", dst_millis: 3600000, info_daylight: "CEST" },
    ZoneNames { id: "US/Hawaii", generic: "HST", standard: "HST", daylight: "HST", long_standard: "Hawaii-Aleutian Standard Time", long_daylight: "Hawaii-Aleutian Daylight Time", dst_millis: 0, info_daylight: "HDT" },
];

use std::{
  borrow::Cow,
  sync::LazyLock,
};

use nutype::nutype;

#[nutype(
  validate(with = validate_strftime, error = Cow<'static,str>),
  derive(Debug, Clone, Serialize, Deserialize, Deref, FromStr)
)]
pub struct TimestampFormat(String);

impl Default for TimestampFormat {
  #[allow(clippy::unwrap_used)]
  fn default() -> Self {
    Self::try_new("%H:%M:%S").unwrap()
  }
}

fn validate_strftime(fmt: &str) -> Result<(), Cow<'static, str>> {
  if fmt.contains("\n") {
    return Err("inline timestamp format string should not contain newline(s)".into());
  }
  let rendered = jiff::fmt::strtime::format(
    fmt,
    &Timestamp::UNIX_EPOCH.to_zoned_datetime(jiff::tz::TimeZone::UTC),
  )
  .map_err(|error| Cow::Owned(error.to_string()))?;
  if rendered.contains('\n') {
    return Err("inline timestamp format string should not contain newline(s)".into());
  }
  Ok(())
}

pub use jiff::Timestamp;

pub fn format_local(timestamp: Timestamp, format: &str) -> jiff::fmt::strtime::Display<'_> {
  timestamp
    .to_zoned_datetime(jiff::tz::TimeZone::system())
    .strftime(format)
}

pub fn ts_from_boot_ns(boot_ns: u64) -> Timestamp {
  // Widen before addition so boot-relative timestamps cannot wrap at u64::MAX.
  Timestamp::from_nanosecond(i128::from(*BOOT_TIME) + i128::from(boot_ns))
    .expect("boot timestamp out of range")
}

static BOOT_TIME: LazyLock<u64> = LazyLock::new(|| {
  let content = std::fs::read_to_string("/proc/stat").expect("Failed to read /proc/stat");
  for line in content.lines() {
    if let Some(boot_time) = line
      .strip_prefix("btime ")
      .and_then(|value| value.parse::<u64>().ok())
    {
      return boot_time * 1_000_000_000;
    }
  }
  panic!("btime is not available in /proc/stat. Am I running on Linux?")
});

#[cfg(test)]
mod tests {
  use std::str::FromStr;

  use test_that::prelude::*;

  use super::*;

  /* ---------------- TimestampFormat ---------------- */

  #[test]
  fn timestamp_format_accepts_valid_strftime() {
    let fmt = TimestampFormat::from_str("%Y-%m-%d %H:%M:%S");
    assert_that!(fmt, ok(anything()));
  }

  #[test]
  fn timestamp_format_rejects_newline() {
    let fmt = TimestampFormat::from_str("%Y-%m-%d\n%H:%M:%S");
    assert_that!(fmt, err(anything()));

    let err = fmt.unwrap_err();
    assert_that!(err, contains_substring("should not contain newline"));
  }

  #[test]
  fn timestamp_format_rejects_invalid_directives_and_expanded_newlines() {
    for format in ["%", "%J", "%H%n%M"] {
      assert!(TimestampFormat::try_new(format).is_err(), "{format}");
    }
    assert!(TimestampFormat::try_new("%%n").is_ok());
  }

  #[test]
  fn timestamp_format_preserves_fractional_seconds_and_offsets() {
    let timestamp: Timestamp = "2025-01-02T03:04:05.123456789+05:30".parse().unwrap();
    let format = TimestampFormat::try_new("%Y-%m-%dT%H:%M:%S%.9f%:z").unwrap();
    let zoned = timestamp.to_zoned_datetime(jiff::tz::offset(5).to_time_zone());
    assert_eq!(
      zoned.strftime(format.as_str()).to_string(),
      "2025-01-02T02:34:05.123456789+05:00"
    );
  }

  #[test]
  fn timestamp_format_deref_works() {
    let fmt = TimestampFormat::from_str("%s").unwrap();
    assert_eq!(&*fmt, "%s");
  }

  /* ---------------- BOOT_TIME ---------------- */

  #[test]
  fn boot_time_is_non_zero() {
    assert_that!(*BOOT_TIME, gt(0));
  }

  #[test]
  fn boot_time_is_reasonable_unix_time() {
    // boot time should be after year 2000
    const YEAR_2000_NS: u64 = 946684800_u64 * 1_000_000_000;
    assert_that!(*BOOT_TIME, gt(YEAR_2000_NS));
  }

  /* ---------------- ts_from_boot_ns ---------------- */

  #[test]
  fn ts_from_boot_ns_zero_matches_boot_time() {
    let ts = ts_from_boot_ns(0);
    let expected = Timestamp::from_nanosecond(i128::from(*BOOT_TIME)).unwrap();

    assert_eq!(ts, expected);
  }

  #[test]
  fn ts_from_boot_ns_is_monotonic() {
    let t1 = ts_from_boot_ns(1_000);
    let t2 = ts_from_boot_ns(2_000);

    assert_that!(t2, gt(t1));
    assert_eq!(t2.as_nanosecond() - t1.as_nanosecond(), 1_000);
  }

  #[test]
  fn ts_from_boot_ns_large_offset() {
    let one_sec = 1_000_000_000;
    let ts = ts_from_boot_ns(one_sec);

    let base = Timestamp::from_nanosecond(i128::from(*BOOT_TIME)).unwrap();

    assert_eq!(ts.as_second(), base.as_second() + 1);
  }

  /* ---------------- serde (nutype derive) ---------------- */

  #[test]
  fn timestamp_format_serde_roundtrip() {
    let fmt = TimestampFormat::from_str("%H:%M:%S").unwrap();

    let json = serde_json::to_string(&fmt).unwrap();
    let de: TimestampFormat = serde_json::from_str(&json).unwrap();

    assert_eq!(&*fmt, &*de);
  }
}

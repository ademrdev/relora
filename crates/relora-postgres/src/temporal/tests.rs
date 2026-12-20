//! Unit tests for the jiff <-> Postgres conversion layer.

use super::*;

#[test]
fn timestamp_pg_micros_round_trip_and_precision() {
    // Postgres epoch and Unix epoch anchors.
    assert_eq!(
        timestamp_to_pg_micros("2000-01-01T00:00:00Z".parse().unwrap()),
        0
    );
    assert_eq!(
        timestamp_to_pg_micros(Timestamp::UNIX_EPOCH),
        -PG_EPOCH_MICROS
    );
    assert_eq!(
        pg_micros_to_timestamp(0).unwrap(),
        "2000-01-01T00:00:00Z".parse::<Timestamp>().unwrap()
    );
    // Microsecond precision round-trips exactly, both sides
    // of both epochs.
    for text in [
        "2026-12-21T03:04:05.123456Z",
        "1969-12-31T23:59:59.999999Z",
        "1900-01-01T00:00:00.000001Z",
        "9999-12-29T23:59:59.999999Z",
        "-004712-01-01T00:00:00Z",
    ] {
        let ts: Timestamp = text.parse().unwrap();
        assert_eq!(
            pg_micros_to_timestamp(timestamp_to_pg_micros(ts)).unwrap(),
            ts,
            "{text}"
        );
    }
    // The jiff minimum instant round-trips too.
    assert_eq!(
        pg_micros_to_timestamp(timestamp_to_pg_micros(Timestamp::MIN)).unwrap(),
        Timestamp::MIN
    );
    // Sub-microsecond nanoseconds floor, including before
    // the Unix epoch (never round up).
    let ts = Timestamp::new(1_700_000_000, 123_456_789).unwrap();
    assert_eq!(
        pg_micros_to_timestamp(timestamp_to_pg_micros(ts)).unwrap(),
        Timestamp::new(1_700_000_000, 123_456_000).unwrap()
    );
    let before = Timestamp::new(-1, -500_000_001).unwrap();
    assert_eq!(
        pg_micros_to_timestamp(timestamp_to_pg_micros(before)).unwrap(),
        Timestamp::new(-1, -500_001_000).unwrap()
    );
}

#[test]
fn timestamp_pg_micros_rejects_infinity_and_out_of_range() {
    assert!(pg_micros_to_timestamp(i64::MAX).is_err());
    assert!(pg_micros_to_timestamp(i64::MIN).is_err());
    // Finite but far outside jiff's year range (Postgres
    // allows up to year 294276).
    assert!(pg_micros_to_timestamp(i64::MAX - 1).is_err());
    assert!(pg_micros_to_timestamp(i64::MIN + 1).is_err());
    let err = pg_micros_to_timestamp(i64::MAX).unwrap_err();
    assert!(err.to_string().contains("infinity"), "{err}");
}

#[test]
fn timestamp_text_parsing_offsets_and_bc() {
    // Offsets normalize to the same instant.
    let utc = parse_pg_timestamp_text("2026-12-21 03:00:00.123456+00").unwrap();
    let jakarta = parse_pg_timestamp_text("2026-12-21 10:00:00.123456+07").unwrap();
    let half = parse_pg_timestamp_text("2026-12-21 08:30:00.123456+05:30").unwrap();
    assert_eq!(utc, jakarta);
    assert_eq!(utc, half);
    assert_eq!(
        utc,
        "2026-12-21T03:00:00.123456Z".parse::<Timestamp>().unwrap()
    );
    // BC years use astronomical numbering (4713 BC = -4712).
    let bc = parse_pg_timestamp_text("4713-01-01 00:00:00+00 BC").unwrap();
    assert_eq!(bc, "-004712-01-01T00:00:00Z".parse::<Timestamp>().unwrap());
    // 1 BC is astronomical year 0.
    assert_eq!(
        parse_pg_timestamp_text("0001-06-15 12:00:00+00 BC").unwrap(),
        "0000-06-15T12:00:00Z".parse::<Timestamp>().unwrap()
    );
    assert!(parse_pg_timestamp_text("infinity").is_err());
    assert!(parse_pg_timestamp_text("-infinity").is_err());
    assert!(parse_pg_timestamp_text("not a timestamp").is_err());
    assert!(parse_pg_timestamp_text("2026-12-21 03:00:00").is_err());
}

#[test]
fn date_pg_days_round_trip() {
    assert_eq!(date_to_pg_days(Date::new(2000, 1, 1).unwrap()), 0);
    assert_eq!(
        date_to_pg_days(Date::new(1970, 1, 1).unwrap()),
        -PG_EPOCH_DAYS
    );
    assert_eq!(pg_days_to_date(0).unwrap(), Date::new(2000, 1, 1).unwrap());
    for (year, month, day) in [
        (2024, 2, 29),
        (1900, 3, 1),
        (2000, 2, 29),
        (1, 1, 1),
        (0, 2, 29),
        (-4712, 1, 1),
        (9999, 12, 31),
        (-9999, 1, 1),
    ] {
        let date = Date::new(year, month, day).unwrap();
        assert_eq!(
            pg_days_to_date(date_to_pg_days(date)).unwrap(),
            date,
            "{date}"
        );
    }
    // Every day across a leap-cycle boundary round-trips.
    let start = date_to_pg_days(Date::new(1999, 12, 1).unwrap());
    for offset in 0..800 {
        let date = pg_days_to_date(start + offset).unwrap();
        assert_eq!(date_to_pg_days(date), start + offset);
    }
}

#[test]
fn date_rejects_infinity_and_out_of_range() {
    assert!(pg_days_to_date(i32::MAX).is_err());
    assert!(pg_days_to_date(i32::MIN).is_err());
    assert!(pg_days_to_date(i32::MAX - 1).is_err());
    assert!(pg_days_to_date(i32::MIN + 1).is_err());
    assert_eq!(
        parse_pg_date_text("2024-02-29").unwrap(),
        Date::new(2024, 2, 29).unwrap()
    );
    assert_eq!(
        parse_pg_date_text("4713-01-01 BC").unwrap(),
        Date::new(-4712, 1, 1).unwrap()
    );
    assert_eq!(
        parse_pg_date_text("0001-01-01 BC").unwrap(),
        Date::new(0, 1, 1).unwrap()
    );
    assert!(parse_pg_date_text("infinity").is_err());
    assert!(parse_pg_date_text("2023-02-29").is_err());
}

#[test]
fn time_pg_micros_round_trip_and_precision() {
    assert_eq!(time_to_pg_micros(Time::new(0, 0, 0, 0).unwrap()), 0);
    assert_eq!(
        time_to_pg_micros(Time::new(23, 59, 59, 999_999_000).unwrap()),
        MICROS_PER_DAY - 1
    );
    for (hour, minute, second, nanos) in [
        (0, 0, 0, 0),
        (6, 30, 0, 5_000),
        (12, 0, 0, 123_456_000),
        (23, 59, 59, 999_999_000),
    ] {
        let time = Time::new(hour, minute, second, nanos).unwrap();
        assert_eq!(pg_micros_to_time(time_to_pg_micros(time)).unwrap(), time);
    }
    // Sub-microsecond nanoseconds floor on encode.
    let time = Time::new(6, 30, 0, 123_456_789).unwrap();
    assert_eq!(
        pg_micros_to_time(time_to_pg_micros(time)).unwrap(),
        Time::new(6, 30, 0, 123_456_000).unwrap()
    );
}

#[test]
fn time_rejects_24_00_and_out_of_range() {
    assert!(pg_micros_to_time(MICROS_PER_DAY).is_err());
    assert!(pg_micros_to_time(-1).is_err());
    assert!(pg_micros_to_time(i64::MAX).is_err());
    assert_eq!(
        parse_pg_time_text("23:59:59.999999").unwrap(),
        Time::new(23, 59, 59, 999_999_000).unwrap()
    );
    assert!(parse_pg_time_text("24:00:00").is_err());
    assert!(parse_pg_time_text("25:00:00").is_err());
}

#[test]
fn type_oids_are_the_postgres_builtins() {
    assert_eq!(PgTimestamp::type_info().oid(), Some(Oid(1184)));
    assert_eq!(PgTimestamp::array_type_info().oid(), Some(Oid(1185)));
    assert_eq!(PgDate::type_info().oid(), Some(Oid(1082)));
    assert_eq!(PgDate::array_type_info().oid(), Some(Oid(1182)));
    assert_eq!(PgTime::type_info().oid(), Some(Oid(1083)));
    assert_eq!(PgTime::array_type_info().oid(), Some(Oid(1183)));
    // Compatibility is OID-based and does not cross types:
    // a naive TIMESTAMP (1114) is not a TIMESTAMPTZ.
    assert!(PgTimestamp::compatible(&PgTypeInfo::with_oid(Oid(1184))));
    assert!(!PgTimestamp::compatible(&PgTypeInfo::with_oid(Oid(1114))));
    assert!(PgTimestamp::array_compatible(&PgTypeInfo::with_oid(Oid(
        1185
    ))));
    assert!(!PgDate::compatible(&PgTypeInfo::with_oid(Oid(1184))));
}

#[test]
fn encode_range_pre_validates_postgres_lower_bound() {
    // Exactly at the Postgres bound encodes; one step before
    // is a clear range error naming the Postgres range.
    let min_ts = pg_micros_to_timestamp(PG_MIN_TIMESTAMP_MICROS).unwrap();
    assert_eq!(timestamp_encode_error(min_ts), None);
    let before =
        Timestamp::from_microsecond(PG_MIN_TIMESTAMP_MICROS + PG_EPOCH_MICROS - 1).unwrap();
    let err = timestamp_encode_error(before).unwrap();
    assert!(err.contains("out of range"), "{err}");
    assert!(err.contains("4713 BC"), "{err}");
    assert!(timestamp_encode_error(Timestamp::MIN).is_some());
    assert_eq!(
        timestamp_encode_error(Timestamp::MAX),
        None,
        "jiff maximum is inside the Postgres range"
    );

    let min_date = pg_days_to_date(PG_MIN_DATE_DAYS).unwrap();
    assert_eq!(date_encode_error(min_date), None);
    let before = pg_days_to_date(PG_MIN_DATE_DAYS - 1).unwrap();
    let err = date_encode_error(before).unwrap();
    assert!(err.contains("out of range"), "{err}");
    assert!(date_encode_error(Date::new(-9999, 1, 1).unwrap()).is_some());
    assert_eq!(date_encode_error(Date::new(9999, 12, 31).unwrap()), None);
}

#[test]
fn jiff_timestamp_bounds_are_the_documented_ones() {
    // The module docs name these exact bounds; pin them so a
    // jiff upgrade that moves them updates the docs too.
    assert_eq!(Timestamp::MIN.to_string(), "-009999-01-02T01:59:59Z");
    assert_eq!(Timestamp::MAX.to_string(), "9999-12-30T22:00:00.999999999Z");
    // One microsecond past MAX (still inside civil year 9999)
    // does not decode.
    let past_max = timestamp_to_pg_micros(Timestamp::MAX) + 1;
    assert!(pg_micros_to_timestamp(past_max).is_err());
}

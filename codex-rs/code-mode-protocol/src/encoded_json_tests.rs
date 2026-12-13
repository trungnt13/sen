use super::is_plain_json;
use super::validate_json;

#[test]
fn plain_json_validates_structure_and_stops_before_ambiguous_values() {
    for input in [
        "null",
        " -12 \r\n",
        r#"{"n":-0,"s":"\\\"\/\b\f\n\r\t","a":[true,false,{},[]]}"#,
        r#"{"value":"$serde_json::private::Number"}"#,
        "1.25",
        "-2e25",
        r#""\uD83D\uDE00""#,
        r#""😀""#,
    ] {
        assert!(is_plain_json(input.as_bytes()), "{input:?}");
        assert!(
            serde_json::from_str::<serde_json::Value>(input).is_ok(),
            "{input:?}"
        );
    }
    for input in [
        "",
        "-",
        "01",
        "0.01e+",
        "1.",
        "1e+-1",
        "true false",
        "[0,]",
        "[0 1]",
        "{0:2}",
        r#"{"a":}"#,
        r#"{"a":0,}"#,
        r#"{"a"=0}"#,
        r#""\xabc""#,
    ] {
        assert!(!is_plain_json(input.as_bytes()), "{input:?}");
        assert!(validate_json(input).is_err(), "{input:?}");
    }
    for input in [
        "9007199254740991",
        "1e301",
        r#"{"$serde_json::private::Number":"2"}"#,
        r#"{"\u0024serde_json::private::RawValue":"2"}"#,
    ] {
        assert!(!is_plain_json(input.as_bytes()), "{input:?}");
        assert!(validate_json(input).is_ok(), "{input:?}");
    }
    for input in [
        r#""\uD800""#,
        r#""\uDD3D""#,
        r#""\uD800\uD800""#,
        r#""\u00fg""#,
    ] {
        assert!(!is_plain_json(input.as_bytes()), "{input:?}");
        assert!(validate_json(input).is_err(), "{input:?}");
    }
}

#[test]
fn plain_json_checks_every_byte_and_matches_serde_depth() {
    for offset in 0..96 {
        let prefix = "a".repeat(offset);
        assert!(is_plain_json(format!(r#""{prefix}\nbar""#).as_bytes()));
        assert!(!is_plain_json(
            format!("\"{prefix}\u{001f}bar\"").as_bytes()
        ));
        let mut bytes = format!("\"{prefix}xbar\"").into_bytes();
        bytes[offset + 1] = 0xff;
        assert!(!is_plain_json(&bytes));
    }
    for depth in [126, 127, 128, 129] {
        let input = format!("{}null{}", "[".repeat(depth), "]".repeat(depth));
        assert_eq!(is_plain_json(input.as_bytes()), depth <= 127, "{depth}");
        assert_eq!(validate_json(&input).is_ok(), depth <= 127, "{depth}");
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(&input).is_ok(),
            depth <= 127,
            "{depth}"
        );
    }
}

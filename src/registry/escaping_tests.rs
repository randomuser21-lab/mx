use super::json_string;

#[test]
fn json_string_escapes_c1_controls() {
    let out = json_string("ok\u{9b}2J\u{9d}");
    assert!(!out.contains('\u{9b}'), "raw CSI survived: {out:?}");
    assert!(out.contains("\\u009b"), "{out}");
    assert!(out.contains("\\u009d"), "{out}");
}

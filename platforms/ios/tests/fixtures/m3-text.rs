fn text_field(w: &ScriptedWda, kind: &str, after: Value) {
    w.on("POST", "/elements", Reply::value(json!([{"ELEMENT":"K"}])));
    w.on("GET", "/element/active", Reply::value(json!({"ELEMENT":"F"})));
    w.on("GET", "/element/F/attribute/type", Reply::value(json!(format!("XCUIElementType{kind}"))));
    w.on("GET", "/element/F/attribute/placeholderValue", Reply::value(Value::Null));
    w.on("GET", "/element/F/attribute/value", Reply::value(after));
    w.once("GET", "/element/F/attribute/value", Reply::value(json!("")));
    w.on("POST", "/wda/keys", Reply::value(Value::Null));
}

type TextScene = (&'static str, Value, bool, Option<phone_use_protocol::ErrorCode>, usize);
fn text_scenes() -> [TextScene; 6] {
    use phone_use_protocol::ErrorCode;
    [
        ("TextField", json!("hello"), false, None, 1),
        ("TextField", json!("hello"), true, None, 2),
        ("SecureTextField", json!("masked"), true, Some(ErrorCode::SubmitNotVerified), 0),
        ("SecureTextField", Value::Null, false, None, 1),
        ("TextField", Value::Null, true, Some(ErrorCode::SubmitNotVerified), 1),
        ("TextField", json!("hel"), true, Some(ErrorCode::FieldMismatch), 2),
    ]
}

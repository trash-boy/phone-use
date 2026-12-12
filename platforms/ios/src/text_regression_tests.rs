// Exercise the same native paste evidence and shared policy used by both hosts, without a device tunnel.
fn regression_field(value: Option<&str>) -> TextField {
    TextField {
        identity: "focused-field".into(),
        context: "app/epoch/geometry".into(),
        value: value.map(|v| SensitiveValue::new(v.into())),
        secure: phone_use_execution::model::Knowledge::Known(false),
        unavailable: Unavailable::Unreadable,
    }
}
struct PasteFixture {
    fields: std::collections::VecDeque<TextField>,
    prior: Option<TextField>,
    paste: Option<crate::text::PasteReadback>,
    answer: bool,
    inputs: usize,
    submits: usize,
    held: bool,
    clipboard_dirty: bool,
    reads: usize,
}
impl TextBackend for PasteFixture {
    fn literal_controls(&self) -> bool {
        true
    }
    fn verification(&self, before: &TextField, after: Option<&TextField>, input: &str, replace: bool) -> Verification {
        crate::text::paste_verification(self.paste, before, after, input, replace)
    }
    fn input_delivery(&self) -> Delivery {
        if self.inputs == 0 { Delivery::NotSent } else { Delivery::Sent }
    }
    fn focus<'a>(
        &'a mut self,
        cx: &'a ExecutionContext<'_>,
    ) -> LocalFuture<'a, Result<Option<TextField>, ExecutionError>> {
        Box::pin(async move {
            self.reads += 1;
            let field = self.fields.pop_front().unwrap();
            if let Some(paste) = self.paste {
                paste.wait_if_uncertain(self.prior.as_ref(), Some(&field), cx).await?;
            }
            self.prior = Some(field.clone());
            Ok(Some(field))
        })
    }
    fn insert<'a>(
        &'a mut self,
        _: &'a str,
        cx: &'a ExecutionContext<'_>,
    ) -> LocalFuture<'a, Result<Delivery, ExecutionError>> {
        Box::pin(async move {
            cx.checkpoint()?;
            self.inputs += 1;
            self.held = true;
            self.clipboard_dirty = true;
            self.paste =
                Some(crate::text::PasteReadback { started: cx.now(), answered: self.answer.then(|| cx.now()) });
            Ok(Delivery::Sent)
        })
    }
    fn cleanup(&mut self) -> LocalFuture<'_, Result<(), ExecutionError>> {
        Box::pin(async move {
            tokio::task::yield_now().await;
            self.held = false;
            self.clipboard_dirty = false;
            Ok(())
        })
    }
    fn submit<'a>(&'a mut self, _: &'a ExecutionContext<'_>) -> LocalFuture<'a, Result<Delivery, ExecutionError>> {
        Box::pin(async move {
            self.submits += 1;
            Ok(Delivery::Sent)
        })
    }
}
async fn paste_fields(
    fields: [TextField; 2],
    input: &str,
    answer: bool,
    submit: bool,
) -> (Response, PasteFixture, Duration) {
    let mut b = PasteFixture {
        fields: fields.into(),
        prior: None,
        paste: None,
        answer,
        inputs: 0,
        submits: 0,
        held: false,
        clipboard_dirty: false,
        reads: 0,
    };
    let start = tokio::time::Instant::now();
    let response = execute(&mut b, InputContext::default(), input, submit).await;
    let elapsed = start.elapsed();
    assert!(!b.held && !b.clipboard_dirty, "paste returned before key/clipboard cleanup");
    (response, b, elapsed)
}
async fn paste_scene(
    before: Option<&str>,
    after: Option<&str>,
    input: &str,
    answer: bool,
    submit: bool,
) -> (Response, PasteFixture, Duration) {
    paste_fields([regression_field(before), regression_field(after)], input, answer, submit).await
}
#[tokio::test(start_paused = true)]
async fn core_native_paste_unchanged_selection_requires_our_prompt_and_1500ms() {
    for answered in [false, true] {
        let (r, b, elapsed) = paste_scene(Some("设置"), Some("设置"), "设置", answered, false).await;
        assert_eq!(elapsed, Duration::from_millis(if answered { 1500 } else { 5000 }));
        assert_eq!((b.inputs, b.submits, b.reads), (1, 0, 2));
        if answered {
            assert!(
                matches!(r, Response::Text { outcome: Some(Outcome { field_verified: Some(false), .. }), .. }),
                "{r:?}"
            );
        } else {
            assert!(matches!(r, Response::Error { .. }), "{r:?}");
        }
    }
    // Acknowledging the prompt cannot authorize submitting an ambiguous value.
    let (r, b, _) = paste_scene(Some("设置"), Some("设置"), "设置", true, true).await;
    assert!(
        matches!(r, Response::Error { error: Some(e), .. } if e.code == phone_use_protocol::ErrorCode::SubmitNotVerified)
    );
    assert_eq!(b.submits, 0);
}
#[tokio::test(start_paused = true)]
async fn core_native_paste_unreadable_returns_1500ms_after_answer_or_at_original_deadline() {
    for answered in [false, true] {
        let (r, b, elapsed) = paste_scene(None, None, "设置", answered, false).await;
        assert_eq!(elapsed, Duration::from_millis(if answered { 1500 } else { 5000 }));
        assert!(
            matches!(r, Response::Text { outcome: Some(Outcome { field_verified: Some(false), .. }), .. }),
            "{r:?}"
        );
        assert_eq!((b.inputs, b.submits, b.reads), (1, 0, 2));
        assert_eq!(b.paste.unwrap().remaining(elapsed), Duration::ZERO);
    }
}
#[tokio::test(start_paused = true)]
async fn core_native_paste_whitespace_changes_are_unverified_without_retyping() {
    for (before, after, input) in [
        ("", "北京", "北京\n"),
        ("", "北京 ", "北京\n"),
        ("", "北京 上海", "北京\n上海"),
        ("abc", "abc def ", " def\n"),
        ("", "北京", " 北京 "),
    ] {
        let (r, b, _) = paste_scene(Some(before), Some(after), input, true, false).await;
        assert!(
            matches!(r, Response::Text { outcome: Some(Outcome { field_verified: Some(false), .. }), .. }),
            "{input:?}: {r:?}"
        );
        assert_eq!((b.inputs, b.submits), (1, 0));
    }
    for (before, after, input) in
        [("", "设置", "设置"), ("设置", "设置设置", "设置"), ("", "130 1234 5678", "13012345678")]
    {
        let (r, b, _) = paste_scene(Some(before), Some(after), input, true, false).await;
        assert!(matches!(r, Response::Text { outcome: Some(Outcome { field_verified: Some(true), .. }), .. }), "{r:?}");
        assert_eq!(b.inputs, 1);
    }
    for (before, after, input) in [("时钟", "时钟", "设置"), ("1", "11", "11"), ("", "", " ")] {
        let (r, b, _) = paste_scene(Some(before), Some(after), input, true, false).await;
        assert!(matches!(r, Response::Error { .. }), "{r:?}");
        assert_eq!(b.inputs, 1);
    }
}
#[test]
fn core_native_replace_binds_one_readable_field_and_compares_its_full_value() {
    let mut screen = text_screen();
    let tree = phone_use_ui::Tree::default();
    screen.app[0].value = "wifi".into();
    let before = native_field(&screen, &tree, 1).unwrap();
    let mut unrelated = screen.app[0].clone();
    unrelated.focused = false;
    unrelated.value = "wi".into();
    screen.app.push(unrelated);
    assert_eq!(native_field(&screen, &tree, 1).unwrap().value.unwrap().expose(), "wifi");
    let unchanged = native_field(&screen, &tree, 1).unwrap();
    assert_eq!(text::verify_input(&before, Some(&unchanged), "wi", true), Verification::Mismatch);
    screen.app[0].value = "wi".into();
    let after = native_field(&screen, &tree, 1).unwrap();
    assert_eq!(text::verify_input(&before, Some(&after), "wi", true), Verification::Verified);
    screen.app[0].placeholder = "搜索".into();
    screen.app[0].value = "搜索".into();
    let empty = native_field(&screen, &tree, 1).unwrap();
    assert_eq!(text::verify_input(&before, Some(&empty), "", true), Verification::Verified);
    screen.app[1].focused = true;
    assert!(native_field(&screen, &tree, 1).is_none());
    screen.app[1].focused = false;
    screen.app[0].value_readable = false;
    assert!(native_field(&screen, &tree, 1).unwrap().value.is_none());
    screen.app[0].value_readable = true;
    screen.app[0].xc_type = 50;
    assert_eq!(native_field(&screen, &tree, 1).unwrap().unavailable, Unavailable::Secure);
    screen.app[0].xc_type = 49;
    screen.app_complete = false;
    assert_eq!(native_field(&screen, &tree, 1).unwrap().unavailable, Unavailable::Incomplete);
}

#[tokio::test(start_paused = true)]
async fn core_native_secure_paste_finishes_after_prompt_without_claiming_readback() {
    for answered in [false, true] {
        let mut fields = [regression_field(None), regression_field(None)];
        for field in &mut fields {
            field.secure = phone_use_execution::model::Knowledge::Known(true);
            field.unavailable = Unavailable::Secure;
        }
        let (r, b, elapsed) = paste_fields(fields, "secret", answered, false).await;
        assert_eq!(elapsed, Duration::from_millis(if answered { 1500 } else { 5000 }));
        assert!(
            matches!(r, Response::Text { outcome: Some(Outcome { field_verified: Some(false), .. }), .. }),
            "{r:?}"
        );
        assert_eq!((b.inputs, b.submits), (1, 0));
        assert!(!b.held && !b.clipboard_dirty);
    }
}
#[tokio::test(start_paused = true)]
async fn core_native_paste_cancelled_during_ack_wait_has_already_released_keys_and_clipboard() {
    let mut b = PasteFixture {
        fields: [regression_field(None), regression_field(None)].into(),
        prior: None,
        paste: None,
        answer: true,
        inputs: 0,
        submits: 0,
        held: false,
        clipboard_dirty: false,
        reads: 0,
    };
    let input = InputContext::default();
    let abort = crate::Abort::new();
    input.reset(abort.clone());
    let cancel = tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(500)).await;
        abort.cancel();
    });
    let r = execute(&mut b, input, "hello", false).await;
    cancel.await.unwrap();
    assert!(
        matches!(r, Response::Error { error: Some(e), .. } if e.code == phone_use_protocol::ErrorCode::Cancelled && e.delivery == Delivery::Sent)
    );
    assert_eq!((b.inputs, b.submits), (1, 0));
    assert!(!b.held && !b.clipboard_dirty);
}

#[tokio::test(start_paused = true)]
async fn core_native_paste_never_attributes_another_field_or_context_to_the_original() {
    for context_change in [false, true] {
        let before = regression_field(Some("设置"));
        let mut after = before.clone();
        if context_change {
            after.context = "other-app".into();
        } else {
            after.identity = "other-field".into();
        }
        let (r, b, _) = paste_fields([before, after], "设置", true, false).await;
        assert!(
            matches!(r, Response::Error { error: Some(e), .. } if e.code == phone_use_protocol::ErrorCode::ContextChanged)
        );
        assert_eq!((b.inputs, b.submits), (1, 0));
    }
}

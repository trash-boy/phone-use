use super::*;
use base64::Engine;
use phone_use_protocol::planner::{MAX_REFERENCE_BYTES, MAX_REFERENCES, MAX_TOTAL_REFERENCE_BYTES};
use web_sys::{FileList, HtmlInputElement};

#[derive(Clone)]
struct Image {
    id: String,
    name: String,
    preview: String,
    size: f64,
}
#[derive(Clone, Copy)]
pub(super) struct TaskImages {
    entries: RwSignal<Vec<Image>>,
    pub uploading: RwSignal<bool>,
    error: RwSignal<UiText>,
}
impl TaskImages {
    pub fn new(c: Console) -> Self {
        let images = Self {
            entries: RwSignal::new(vec![]),
            uploading: RwSignal::new(false),
            error: RwSignal::new(UiText::Empty),
        };
        let session = Memo::new(move |_| c.device.session.with(|s| string(s, "id")));
        Effect::new(move |_| {
            let _ = session.get();
            images.entries.set(vec![]);
            images.uploading.set(false);
            images.error.set(UiText::Empty);
        });
        images
    }
    pub fn ids(self) -> Vec<String> {
        self.entries.with_untracked(|entries| entries.iter().map(|image| image.id.clone()).collect())
    }
    /// Acknowledgements belong to one submission, not to the current composer.
    pub fn acknowledge(self, submitted: &[String]) {
        if !submitted.is_empty() {
            self.entries.update(|entries| entries.retain(|image| !submitted.contains(&image.id)));
        }
    }
    pub fn add(self, c: Console, files: FileList) {
        if self.uploading.get_untracked() {
            return;
        }
        let session = c.device.session_id();
        if session.is_empty() {
            self.error.set("请连接手机后添加图片".into());
            return;
        }
        let files: Vec<_> = (0..files.length()).filter_map(|i| files.item(i)).collect();
        if files.is_empty() {
            return;
        }
        self.uploading.set(true);
        self.error.set(UiText::Empty);
        spawn_local(async move {
            for file in files {
                if !c.device.is_current(&session) {
                    return;
                }
                let result = async {
                    let mime = file.type_();
                    if !["image/jpeg", "image/png"].contains(&mime.as_str()) {
                        return Err(UiText::Key("仅支持 JPEG、PNG 图片"));
                    }
                    let size = file.size();
                    let entries = self.entries.get_untracked();
                    if size <= 0.0 || size > MAX_REFERENCE_BYTES as f64 {
                        return Err(UiText::Key("单张图片不能超过 5 MiB"));
                    }
                    if entries.len() >= MAX_REFERENCES
                        || entries.iter().map(|i| i.size).sum::<f64>() + size > MAX_TOTAL_REFERENCE_BYTES as f64
                    {
                        return Err(UiText::Key("最多添加 6 张图片，总计不能超过 20 MiB"));
                    }
                    let bytes = resolved(file.array_buffer().into()).await?;
                    if !c.device.is_current(&session) {
                        return Ok(());
                    }
                    let data =
                        base64::engine::general_purpose::STANDARD.encode(js_sys::Uint8Array::new(&bytes).to_vec());
                    let name = file.name();
                    let uploaded =
                        resolved(c.device.client().upload_attachment(name.clone(), mime.clone(), data.clone()).into())
                            .await?;
                    if c.device.is_current(&session) {
                        self.entries.update(|entries| {
                            entries.push(Image {
                                id: text(&uploaded, "id"),
                                name,
                                preview: format!("data:{mime};base64,{data}"),
                                size,
                            })
                        });
                    }
                    Ok::<_, UiText>(())
                }
                .await;
                if let Err(e) = result {
                    if c.device.is_current(&session) {
                        self.error.set(e);
                    }
                    break;
                }
            }
            if c.device.is_current(&session) {
                self.uploading.set(false);
            }
        });
    }
    fn remove(self, c: Console, id: String) {
        if self.uploading.get_untracked() {
            return;
        }
        let session = c.device.session_id();
        self.uploading.set(true);
        self.error.set(UiText::Empty);
        let pending = c.device.client().delete_attachment(id.clone());
        spawn_local(async move {
            let result = resolved(pending.into()).await;
            if !c.device.is_current(&session) {
                return;
            }
            // The server may already have expired the file while this draft was open.
            match result {
                Err(e) if !matches!(number(&e, "status") as u16, 404 | 410) => self.error.set(e.into()),
                _ => self.entries.update(|entries| entries.retain(|image| image.id != id)),
            }
            self.uploading.set(false);
        });
    }
}

/// Add-image button for the composer toolbar.
#[component]
pub(super) fn ImagePicker(c: Console, images: TaskImages) -> impl IntoView {
    view! {
        <label class="image-picker icon-button" title=move || tr("添加图片（也可粘贴或拖入）")>
            <Icon name="image" />
            <span class="sr-only">{move || tr("添加图片")}</span>
            <input
                type="file"
                accept="image/jpeg,image/png"
                multiple
                aria-label=move || tr("添加任务图片")
                disabled=move || images.uploading.get() || c.device.session.with(Value::is_null)
                on:change=move |event| {
                    if let Some(input) = event.current_target().and_then(|v| v.dyn_into::<HtmlInputElement>().ok()) {
                        if let Some(files) = input.files() {
                            images.add(c, files);
                        }
                        input.set_value("");
                    }
                }
            />
        </label>
    }
}

/// Selected reference images and upload status above the composer input.
#[component]
pub(super) fn Thumbnails(c: Console, images: TaskImages) -> impl IntoView {
    view! {
        <Show when=move || images.uploading.get() || !images.entries.with(Vec::is_empty)>
            <div class="image-thumbnails">
                {move || images.entries.get().into_iter().map(|image| {
                    let id = image.id.clone();
                    view! {
                        <figure>
                            <img src=image.preview alt=image.name.clone() />
                            <figcaption>{image.name}</figcaption>
                            <button
                                type="button"
                                aria-label=move || tr("移除图片")
                                disabled=move || images.uploading.get()
                                on:click=move |_| images.remove(c, id.clone())
                            >
                                <Icon name="close" />
                            </button>
                        </figure>
                    }
                }).collect_view()}
                <Show when=move || images.uploading.get()>
                    <span class="hint">{move || tr("图片上传中…")}</span>
                </Show>
            </div>
        </Show>
        <Show when=move || !images.error.with(UiText::is_empty)>
            <p class="inline-error" role="alert">{move || images.error.with(UiText::render)}</p>
        </Show>
    }
}

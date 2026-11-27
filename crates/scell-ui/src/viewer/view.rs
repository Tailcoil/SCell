//! 查看器标签的内容：加载文件，按类型显示编辑器、Markdown 预览或图片，保存回原处。

use std::sync::Arc;

use gpui_kit::component::input::{Editor, EditorState, InputEvent};
use gpui_kit::component::text::TextView;
use gpui_kit::component::{ActiveTheme, Icon, Selectable, Sizable, WindowExt, h_flex, v_flex};
use gpui_kit::{
    App, AppContext, Context, Entity, FocusHandle, Focusable, Image, ImageFormat,
    InteractiveElement, IntoElement, KeyBinding, ObjectFit, ParentElement, Render, SharedString,
    StatefulInteractiveElement, Styled, StyledImage, Subscription, Window, div, img,
    prelude::FluentBuilder,
};
use rust_i18n::t;

use super::kind::{self, Kind};
use super::text::{self, TextFormat};
use super::{FileRef, OpenWith, Stamp, read_all, write_all};
use crate::app::AppState;
use crate::ui::form::icon_button;

gpui_kit::actions!(file_view, [Save, TogglePreview]);

pub(crate) const CONTEXT: &str = "FileView";

/// 超过这个大小的文本交给本机应用：编辑器能处理，但整份读进内存、整份写回不划算。
const TEXT_LIMIT: u64 = 8 * 1024 * 1024;
const IMAGE_LIMIT: u64 = 64 * 1024 * 1024;

pub(super) fn bind_keys(cx: &mut App) {
    cx.bind_keys(key_bindings());
}

fn key_bindings() -> [KeyBinding; 2] {
    // KeyBinding::new 不认 `secondary-`，按平台写明
    let (save, preview) = if cfg!(target_os = "macos") {
        ("cmd-s", "cmd-shift-v")
    } else {
        ("ctrl-s", "ctrl-shift-v")
    };
    let ctx = Some(CONTEXT);
    [
        KeyBinding::new(save, Save, ctx),
        KeyBinding::new(preview, TogglePreview, ctx),
    ]
}

enum Body {
    Loading,
    Failed(SharedString),
    /// 内建查看器打不开：二进制或过大。
    Unsupported(SharedString),
    Text(Doc),
    Image(Arc<Image>),
}

/// 打开的文本。
struct Doc {
    editor: Entity<EditorState>,
    format: TextFormat,
    /// 每次编辑加一；保存开始时记下，保存完成时没有新的编辑才算已保存。
    version: u64,
    saved_version: u64,
    /// Markdown 文件显示渲染结果；其他文本为 `None`。
    preview: Option<bool>,
    _changes: Subscription,
}

impl Doc {
    fn dirty(&self) -> bool {
        self.version != self.saved_version
    }
}

pub(crate) struct FileView {
    file: FileRef,
    kind: Kind,
    body: Body,
    /// 读入或上次保存后的远端状态。
    stamp: Option<Stamp>,
    saving: bool,
    focus: FocusHandle,
}

impl FileView {
    pub(crate) fn new(file: FileRef, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let kind = Kind::of(&file.name).unwrap_or(Kind::Text);
        let mut this = Self {
            file,
            kind,
            body: Body::Loading,
            stamp: None,
            saving: false,
            focus: cx.focus_handle(),
        };
        this.load(window, cx);
        this
    }

    pub(crate) fn file(&self) -> &FileRef {
        &self.file
    }

    pub(crate) fn dirty(&self) -> bool {
        matches!(&self.body, Body::Text(doc) if doc.dirty())
    }

    pub(crate) fn icon(&self) -> Icon {
        Icon::new(match self.kind {
            Kind::Image(_) => gpui_kit::assets::IconName::FileImage,
            Kind::Markdown | Kind::Text => gpui_kit::assets::IconName::FileCode,
        })
    }

    /// 标签上的标题：文件名，有未保存的修改时前面加圆点。
    pub(crate) fn title(&self) -> SharedString {
        if self.dirty() {
            format!("● {}", self.file.name).into()
        } else {
            self.file.name.clone()
        }
    }

    fn limit(&self) -> u64 {
        match self.kind {
            Kind::Image(_) => IMAGE_LIMIT,
            Kind::Text | Kind::Markdown => TEXT_LIMIT,
        }
    }

    fn load(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let limit = self.limit();
        if self.file.size.is_some_and(|s| s > limit) {
            self.body = Body::Unsupported(too_large(limit));
            return;
        }
        self.body = Body::Loading;
        cx.notify();
        let mut fs = self.file.fs.clone();
        let path = self.file.path.clone();
        let sessions = cx.global::<AppState>().sessions.clone();
        let svg = self.kind == Kind::Image(ImageFormat::Svg);
        cx.spawn_in(window, async move |this, cx| {
            let mut result = fs
                .run(&sessions, move |vfs| {
                    let path = path.clone();
                    async move {
                        let metadata = vfs.stat(&path).await?;
                        let bytes = read_all(vfs.as_ref(), &path, limit).await?;
                        Ok((Stamp::of(&metadata), bytes))
                    }
                })
                .await;
            if svg && let Ok((_, Some(bytes))) = &mut result {
                let source = std::mem::take(bytes);
                let png = cx
                    .background_executor()
                    .spawn(async move { rasterize_svg(&source) })
                    .await;
                match png {
                    Some(png) => *bytes = png,
                    None => result = Err(t!("viewer.bad_image").into_owned()),
                }
            }
            let _ = this.update_in(cx, |this, window, cx| {
                this.file.fs = fs;
                this.loaded(result, window, cx);
            });
        })
        .detach();
    }

    fn loaded(
        &mut self,
        result: Result<(Stamp, Option<Vec<u8>>), String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        cx.notify();
        let (stamp, bytes) = match result {
            Ok(loaded) => loaded,
            Err(e) => {
                self.body = Body::Failed(e.into());
                return;
            }
        };
        let Some(bytes) = bytes else {
            self.body = Body::Unsupported(too_large(self.limit()));
            return;
        };
        self.stamp = Some(stamp);
        self.body = match self.kind {
            // SVG 已在加载时栅格化成 PNG
            Kind::Image(ImageFormat::Svg) => {
                Body::Image(Arc::new(Image::from_bytes(ImageFormat::Png, bytes)))
            }
            Kind::Image(format) => Body::Image(Arc::new(Image::from_bytes(format, bytes))),
            Kind::Text | Kind::Markdown => match text::decode(&bytes, self.file.fs.encoding) {
                Some((content, format)) => Body::Text(self.doc(content, format, window, cx)),
                None => Body::Unsupported(t!("viewer.binary").into()),
            },
        };
        if self.focus.contains_focused(window, cx) {
            self.focus_body(window, cx);
        }
    }

    fn doc(
        &self,
        content: String,
        format: TextFormat,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Doc {
        let first_line = content.lines().next().unwrap_or_default();
        let language = kind::language(&self.file.name, first_line);
        let editor = cx.new(|cx| {
            EditorState::new(window, cx)
                .language(language)
                .line_number(true)
                .searchable(true)
                .soft_wrap(self.kind == Kind::Markdown)
                .default_value(content)
        });
        let changes = cx.subscribe(&editor, |this, _, event: &InputEvent, cx| {
            if let (InputEvent::Change, Body::Text(doc)) = (event, &mut this.body) {
                doc.version += 1;
                cx.notify();
            }
        });
        Doc {
            editor,
            format,
            version: 0,
            saved_version: 0,
            preview: (self.kind == Kind::Markdown).then_some(true),
            _changes: changes,
        }
    }

    /// 把焦点交给内容：编辑器，或预览与图片时的视图本身。
    pub(crate) fn focus_body(&self, window: &mut Window, cx: &mut App) {
        match &self.body {
            Body::Text(doc) if doc.preview != Some(true) => {
                doc.editor.update(cx, |e, cx| e.focus(window, cx));
            }
            _ => window.focus(&self.focus, cx),
        }
    }

    fn toggle_preview(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Body::Text(doc) = &mut self.body
            && let Some(preview) = &mut doc.preview
        {
            *preview = !*preview;
            self.focus_body(window, cx);
            cx.notify();
        }
    }

    /// 保存；`force` 时不检查远端是否在别处被改过。
    fn save(&mut self, force: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Body::Text(doc) = &self.body else {
            return;
        };
        if self.saving || !doc.dirty() {
            return;
        }
        let content = doc.editor.read(cx).value();
        let Some(bytes) = text::encode(&content, doc.format) else {
            let message = t!("viewer.unencodable", encoding = doc.format.encoding.name());
            notify_error(message.into_owned(), window, cx);
            return;
        };
        let version = doc.version;
        let expected = self.stamp;
        self.saving = true;
        let mut fs = self.file.fs.clone();
        let path = self.file.path.clone();
        let sessions = cx.global::<AppState>().sessions.clone();
        cx.spawn_in(window, async move |this, cx| {
            let result = fs
                .run(&sessions, move |vfs| {
                    let path = path.clone();
                    let bytes = bytes.clone();
                    async move {
                        if !force && Some(Stamp::of(&vfs.stat(&path).await?)) != expected {
                            return Ok(None);
                        }
                        write_all(vfs.as_ref(), &path, bytes).await?;
                        Ok(Some(Stamp::of(&vfs.stat(&path).await?)))
                    }
                })
                .await;
            let _ = this.update_in(cx, |this, window, cx| {
                this.file.fs = fs;
                this.saving = false;
                this.saved(result, version, window, cx);
            });
        })
        .detach();
    }

    fn saved(
        &mut self,
        result: Result<Option<Stamp>, String>,
        version: u64,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match result {
            Ok(Some(stamp)) => {
                self.stamp = Some(stamp);
                if let Body::Text(doc) = &mut self.body {
                    doc.saved_version = version;
                }
                if let Some(dir) = self.file.path.parent() {
                    crate::files::dir_changed(self.file.fs.key.clone(), dir, cx);
                }
                cx.notify();
            }
            Ok(None) => self.confirm_overwrite(window, cx),
            Err(e) => notify_error(t!("viewer.save_failed", err = e).into_owned(), window, cx),
        }
    }

    fn confirm_overwrite(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let view = cx.entity().downgrade();
        window.open_alert_dialog(cx, move |alert, _, cx| {
            let view = view.clone();
            alert
                .bg(crate::appearance::Appearance::surface(cx))
                .title(t!("viewer.changed_remotely").to_string())
                .description(t!("viewer.changed_remotely_detail").to_string())
                .show_cancel(true)
                .ok_text(t!("viewer.overwrite").to_string())
                .ok_variant(gpui_kit::component::button::ButtonVariant::Danger)
                .on_ok(move |_, window, cx| {
                    let _ = view.update(cx, |v, cx| v.save(true, window, cx));
                    true
                })
        });
    }

    fn open_externally(&self, window: &mut Window, cx: &mut App) {
        super::open(self.file.clone(), OpenWith::System, window, cx);
    }

    fn toolbar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let path = self.file.fs.display_path(&self.file.path);
        let (preview, status, dirty) = match &self.body {
            Body::Text(doc) => (doc.preview, status(doc.format), doc.dirty()),
            _ => (None, None, false),
        };
        h_flex()
            .flex_none()
            .h_8()
            .px_2()
            .gap_1()
            .text_xs()
            .text_color(theme.muted_foreground)
            .child(div().flex_1().min_w_0().truncate().child(path))
            .when_some(status, |this, status| this.child(status))
            .when_some(preview, |this, on| {
                this.child(
                    icon_button(
                        "viewer-preview",
                        gpui_kit::assets::IconName::Eye,
                        t!("viewer.preview"),
                    )
                    .selected(on)
                    .on_click(cx.listener(|this, _, window, cx| this.toggle_preview(window, cx))),
                )
            })
            .child(
                icon_button(
                    "viewer-external",
                    gpui_kit::assets::IconName::AppWindow,
                    t!("files.open_system"),
                )
                .on_click(cx.listener(|this, _, window, cx| this.open_externally(window, cx))),
            )
            .when(dirty, |this| {
                this.child(
                    icon_button(
                        "viewer-save",
                        gpui_kit::assets::IconName::Save,
                        t!("viewer.save"),
                    )
                    .loading(self.saving)
                    .on_click(cx.listener(|this, _, window, cx| this.save(false, window, cx))),
                )
            })
    }

    fn body(&self, cx: &mut Context<Self>) -> gpui_kit::AnyElement {
        let theme = cx.theme();
        let centered = |child: gpui_kit::AnyElement| {
            v_flex()
                .size_full()
                .items_center()
                .justify_center()
                .gap_3()
                .text_sm()
                .text_color(theme.muted_foreground)
                .child(child)
        };
        match &self.body {
            Body::Loading => div().size_full().into_any_element(),
            Body::Failed(message) => centered(
                v_flex()
                    .items_center()
                    .gap_3()
                    .child(div().text_color(theme.danger).child(message.clone()))
                    .child(
                        gpui_kit::component::button::Button::new("viewer-retry")
                            .label(t!("files.retry").to_string())
                            .small()
                            .outline()
                            .on_click(cx.listener(|this, _, window, cx| this.load(window, cx))),
                    )
                    .into_any_element(),
            )
            .into_any_element(),
            Body::Unsupported(message) => centered(
                v_flex()
                    .items_center()
                    .gap_3()
                    .child(message.clone())
                    .child(
                        gpui_kit::component::button::Button::new("viewer-open-system")
                            .label(t!("files.open_system").to_string())
                            .icon(Icon::new(gpui_kit::assets::IconName::AppWindow))
                            .small()
                            .outline()
                            .on_click(
                                cx.listener(|this, _, window, cx| this.open_externally(window, cx)),
                            ),
                    )
                    .into_any_element(),
            )
            .into_any_element(),
            Body::Image(image) => div()
                .id("viewer-image")
                .size_full()
                .p_4()
                .flex()
                .items_center()
                .justify_center()
                .child(
                    img(image.clone())
                        .max_w_full()
                        .max_h_full()
                        .object_fit(ObjectFit::ScaleDown),
                )
                .into_any_element(),
            Body::Text(doc) if doc.preview == Some(true) => div()
                .id("viewer-markdown")
                .size_full()
                .overflow_y_scroll()
                .px_6()
                .py_4()
                .child(
                    TextView::markdown("viewer-markdown-text", doc.editor.read(cx).value())
                        .selectable(true),
                )
                .into_any_element(),
            Body::Text(doc) => Editor::new(&doc.editor)
                .bordered(false)
                .h_full()
                .into_any_element(),
        }
    }
}

/// 非 UTF-8 编码、CRLF 换行这类和常见情况不同的格式，显示在工具栏上。
fn status(format: TextFormat) -> Option<SharedString> {
    let mut parts = Vec::new();
    if format.encoding != scell_session::Encoding::UTF_8 {
        parts.push(format.encoding.name().to_owned());
    }
    if format.bom {
        parts.push("BOM".to_owned());
    }
    if format.crlf {
        parts.push("CRLF".to_owned());
    }
    (!parts.is_empty()).then(|| parts.join(" · ").into())
}

/// 栅格化 SVG。GPUI 的 SVG 图片路径会让窗口画不出首帧，这里自己画成 PNG 再显示。
/// 长边画到约 2048 像素，缩放后仍清晰；超大的图按比例缩小。
fn rasterize_svg(bytes: &[u8]) -> Option<Vec<u8>> {
    use resvg::{tiny_skia, usvg};
    const LONG_EDGE: f32 = 2048.;
    let mut options = usvg::Options::default();
    // 加载系统字体较慢，只在有文字时加载
    if bytes.windows(5).any(|w| w == b"<text") {
        options.fontdb_mut().load_system_fonts();
    }
    let tree = usvg::Tree::from_data(bytes, &options).ok()?;
    let size = tree.size();
    let scale = (LONG_EDGE / size.width().max(size.height())).min(8.);
    let width = (size.width() * scale).ceil() as u32;
    let height = (size.height() * scale).ceil() as u32;
    let mut pixmap = tiny_skia::Pixmap::new(width, height)?;
    resvg::render(
        &tree,
        tiny_skia::Transform::from_scale(scale, scale),
        &mut pixmap.as_mut(),
    );
    pixmap.encode_png().ok()
}

fn too_large(limit: u64) -> SharedString {
    t!("viewer.too_large", size = crate::files::format_size(limit))
        .into_owned()
        .into()
}

fn notify_error(message: String, window: &mut Window, cx: &mut App) {
    use gpui_kit::component::notification::Notification;
    window.push_notification(Notification::error(message), cx);
}

impl Focusable for FileView {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl Render for FileView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        v_flex()
            .key_context(CONTEXT)
            .track_focus(&self.focus)
            .size_full()
            .on_action(cx.listener(|this, _: &Save, window, cx| this.save(false, window, cx)))
            .on_action(
                cx.listener(|this, _: &TogglePreview, window, cx| this.toggle_preview(window, cx)),
            )
            .child(self.toolbar(cx))
            .child(div().flex_1().min_h_0().child(self.body(cx)))
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn svg_rasterizes() {
        let svg = br#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 16 8"><rect width="16" height="8"/></svg>"#;
        let png = super::rasterize_svg(svg).expect("能栅格化");
        assert!(png.starts_with(b"\x89PNG"));
        assert!(super::rasterize_svg(b"not svg").is_none());
    }

    #[test]
    fn key_bindings_parse() {
        // KeyBinding::new 解析失败会直接 panic
        super::key_bindings();
    }
}

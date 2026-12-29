//! Keep the history scene mounted, but route input and accessibility exclusively
//! to the preview. Only explicit commands can copy or send the current image.
use super::*;
use crate::gui::{Host, images::Operation};
use copiago_core::history::{History, StoredClip};
use copiago_ui::{
    history::HistoryRowId,
    panel::preview::{Preview, PreviewAction, PreviewPixels, pixel_limit},
};
use copiago_win::image::{BgraImage, preview_frame, preview_region};
use windows::Win32::UI::Input::KeyboardAndMouse::VK_ESCAPE;

fn focus_id(action: PreviewAction) -> FocusId {
    FocusId(u64::MAX - action as u64)
}

pub(super) struct ImagePreview {
    pub(super) row: HistoryRowId,
    revision: u64,
    view: Preview,
    pressed: Option<PreviewAction>,
    drag: Option<(MouseCapture, PanGesture)>,
    picture_clicked: bool,
    pub(super) detail_due: Option<Instant>,
}

#[derive(Clone, Copy)]
pub(super) struct PreviewRequest {
    row: HistoryRowId,
    revision: u64,
    limit: (u32, u32),
    submitted: bool,
}

impl Host<'_> {
    pub(in crate::gui) fn prepare_preview(&mut self, now: Instant) {
        if !self.popup.visible() {
            self.images.cancel(Operation::Preview);
            return;
        }
        if let Some(preview) = self.popup.preview.as_mut() {
            // Invalidate queued work immediately, even during the debounce.
            if preview.detail_due.is_some() {
                self.images.cancel(Operation::Preview);
            }
            if !preview.detail_due.is_some_and(|due| due <= now) {
                return;
            }
            preview.detail_due = None;
            let Some((rect, limit)) = preview.view.detail_request() else {
                return;
            };
            let row = preview.row;
            let revision = preview.revision;
            let data_dir = self.data_dir.clone();
            self.images.submit(
                Operation::Preview,
                move || {
                    let StoredClip::Image(bytes) = preview_image(&data_dir, row)? else {
                        return None;
                    };
                    preview_region(&bytes, rect, limit).ok()
                },
                move |host, image, _| {
                    // A late result can only refine the still-visible, unchanged crop.
                    if let Some(image) = image
                        && host.popup.visible()
                        && let Some(p) = host.popup.preview.as_mut()
                        && p.row == row
                        && p.revision == revision
                        && p.current(&host.history_page)
                        && p.detail_due.is_none()
                        && p.view.detail_request() == Some((rect, limit))
                        && let Some(scene) = host.popup.host.as_ref().and_then(|h| h.scene())
                        && let Err(error) =
                            p.view
                                .show_detail(scene, rect, image.dimensions(), image.pixels())
                    {
                        host.render_failed(error);
                    }
                },
            );
            return;
        }
        let Some(request) = self.popup.loading_preview.as_mut() else {
            self.images.cancel(Operation::Preview);
            return;
        };
        if request.submitted {
            return;
        }
        request.submitted = true;
        let request = *request;
        let data_dir = self.data_dir.clone();
        self.images.submit(
            Operation::Preview,
            move || original(preview_image(&data_dir, request.row), request.limit),
            move |host, picture, now| {
                if let Err(error) = host.popup.finish_preview(&host.history_page, picture, now) {
                    host.render_failed(error);
                }
            },
        );
    }
}

struct PanGesture {
    last: Vector2,
    dragged: bool,
}

impl PanGesture {
    fn delta(&mut self, point: Vector2) -> Option<Vector2> {
        let delta = point - self.last;
        // Ignore click jitter in DIPs. Once dragging, keep it a drag even
        // when the pointer comes back to the original position.
        if !self.dragged && delta.X.abs().max(delta.Y.abs()) < 3.0 {
            return None;
        }
        self.dragged = true;
        self.last = point;
        Some(delta)
    }
}

impl ImagePreview {
    fn moved(&mut self, now: Instant) {
        self.detail_due = Some(now + Duration::from_millis(110));
    }

    fn pointer(&mut self, message: &MSG, point: Vector2, now: Instant) -> Result<()> {
        match message.message {
            WM_LBUTTONDOWN | WM_LBUTTONDBLCLK => {
                self.drag = None;
                // Windows can send DBLCLK on the second press after a drag,
                // or after a click on the thumbnail in the same HWND.
                let clicked = std::mem::take(&mut self.picture_clicked);
                if self.view.on_picture(point) {
                    if message.message == WM_LBUTTONDBLCLK && clicked {
                        if self.view.zoom(point, None)? {
                            self.moved(now);
                        }
                    } else {
                        self.drag = MouseCapture::capture(message.hwnd).map(|guard| {
                            (
                                guard,
                                PanGesture {
                                    last: point,
                                    dragged: false,
                                },
                            )
                        });
                    }
                }
            }
            WM_MOUSEMOVE | WM_LBUTTONUP => {
                if let Some((guard, pan)) = &mut self.drag {
                    if !guard.owns_capture()
                        || (message.message == WM_MOUSEMOVE && message.wParam.0 & 1 == 0)
                    {
                        self.drag = None;
                        return Ok(());
                    }
                    let delta = pan.delta(point);
                    if message.message == WM_LBUTTONUP {
                        self.picture_clicked = !pan.dragged && self.view.on_picture(point);
                        self.drag = None;
                    }
                    if let Some(delta) = delta
                        && self.view.pan(delta)?
                    {
                        self.moved(now);
                    }
                }
            }
            _ => {}
        }
        Ok(())
    }

    pub(super) fn current(&self, history: &HistoryPage) -> bool {
        history.image_revision(self.row) == Some(self.revision)
    }
}

pub(super) fn escape(message: &MSG) -> bool {
    message.message == WM_KEYDOWN && message.wParam.0 == usize::from(VK_ESCAPE.0)
}

fn click(
    pressed: &mut Option<PreviewAction>,
    message: u32,
    hover: Option<PreviewAction>,
) -> Option<PreviewAction> {
    match message {
        WM_LBUTTONDOWN => *pressed = hover,
        // The first release already performed the action.
        WM_LBUTTONDBLCLK | WM_MOUSELEAVE => *pressed = None,
        WM_LBUTTONUP => return pressed.take().filter(|action| Some(*action) == hover),
        _ => {}
    }
    None
}

fn preview_image(root: &std::path::Path, row: HistoryRowId) -> Option<StoredClip> {
    match History::new(root).get(row.id).ok()?? {
        StoredClip::Saved(file) => {
            let pin = file.pin().ok()?;
            let bytes =
                crate::clipboard::read_local_image(&pin, copiago_core::clip::MAX_IMAGE_BATCH_BYTES)
                    .ok()?;
            Some(StoredClip::Image(bytes))
        }
        clip => Some(clip),
    }
}

fn original(clip: Option<StoredClip>, limit: (u32, u32)) -> Option<(BgraImage, [u32; 2])> {
    let StoredClip::Image(bytes) = clip? else {
        return None;
    };
    preview_frame(&bytes, limit.0, limit.1).ok()
}

impl Popup<'_> {
    pub(super) fn open_preview(
        &mut self,
        row: HistoryRowId,
        models: Models<'_>,
        now: Instant,
    ) -> Result<()> {
        let Some(revision) = models.history.image_revision(row) else {
            return Ok(());
        };
        self.clear_pointer();
        self.update_pointer(now)?;
        if let Body::History(panel) = &mut self.view.as_mut().unwrap().body {
            panel.pause_scroll(now)?;
        }
        self.resize = None;
        self.next_frame = None;
        self.sample_until = None;
        self.refresh_work_area()?;
        let host = self.host.as_mut().unwrap();
        let available = host.tray_size()?;
        let scene = host.scene().unwrap();
        let limit = pixel_limit(available, scene.scale());
        self.loading_preview = Some(PreviewRequest {
            row,
            revision,
            limit,
            submitted: false,
        });
        Ok(())
    }

    fn finish_preview(
        &mut self,
        history: &HistoryPage,
        picture: Option<(BgraImage, [u32; 2])>,
        now: Instant,
    ) -> Result<()> {
        // A new preview request replaces the old job in the queue. Escape,
        // navigation, focus loss and deletion must never reopen the old view.
        let Some(PreviewRequest { row, revision, .. }) = self.loading_preview.take() else {
            return Ok(());
        };
        if !self.visible()
            || self.screen != Screen::History
            || history.image_revision(row) != Some(revision)
        {
            return Ok(());
        }
        let host = self.host.as_mut().unwrap();
        let available = host.tray_size()?;
        let scene = host.scene().unwrap();
        let language = history.language();
        let view = if let Some((picture, original)) = picture {
            let (w, h) = picture.dimensions();
            Preview::new(
                scene,
                available,
                language,
                row.source,
                Some(PreviewPixels {
                    original,
                    size: [w, h],
                    bgra: picture.pixels(),
                }),
            )
            .or_else(|_| Preview::new(scene, available, language, row.source, None))?
        } else {
            Preview::new(scene, available, language, row.source, None)?
        };
        host.resize_at_tray(view.bounds)?;
        self.view.as_ref().unwrap().visual().SetIsVisible(false)?;
        host.scene()
            .unwrap()
            .content()
            .Children()?
            .InsertAtTop(&view.root)?;
        host.set_focus_elements(
            view.buttons
                .iter()
                .map(|b| FocusElement {
                    id: focus_id(b.action),
                    parent: None,
                    name: b.label.clone(),
                    role: FocusRole::Button,
                    bounds: Some(b.button.bounds()),
                    enabled: true,
                })
                .collect(),
        )?;
        host.set_focused_element(Some(focus_id(PreviewAction::Close)))?;
        self.preview = Some(ImagePreview {
            row,
            revision,
            detail_due: view.detail_request().map(|_| now),
            view,
            pressed: None,
            drag: None,
            picture_clicked: false,
        });
        Ok(())
    }

    pub(super) fn dismiss_preview(&mut self, models: Models<'_>, now: Instant) -> Result<()> {
        self.loading_preview = None;
        let Some(preview) = self.preview.take() else {
            return Ok(());
        };
        self.clear_pointer();
        let host = self.host.as_mut().unwrap();
        host.scene()
            .unwrap()
            .content()
            .Children()?
            .Remove(&preview.view.root)?;
        let bounds = PanelLayout::new(models.history, self.available_height).bounds();
        host.resize_at_tray(bounds)?;
        self.height = bounds.height;
        let view = self.view.as_ref().unwrap();
        let scroll = view.scroll_offset();
        view.visual().SetIsVisible(true)?;
        self.render(models, now)?;
        // A refresh can follow the latest entry when near the bottom. Restore
        // the exact pre-preview offset, clamped only if the list shrank.
        self.view.as_mut().unwrap().restore_scroll(scroll, now)?;
        self.publish_and_decode(models, now)?;
        if preview.current(models.history) {
            self.focus(Target::History(HistoryTarget::Preview(preview.row)))?;
        }
        Ok(())
    }

    pub(in crate::gui) fn preview_row(&self) -> Option<HistoryRowId> {
        self.preview.as_ref().map(|p| p.row)
    }

    pub(in crate::gui) fn feedback(&mut self, text: &str) -> Result<()> {
        let Some(scene) = self.host.as_ref().and_then(|h| h.scene()) else {
            return Ok(());
        };
        let Some(view) = &mut self.view else {
            return Ok(());
        };
        if let Some(preview) = &mut self.preview {
            preview
                .view
                .feedback
                .show(scene, &view.animator, text, None)?;
        } else if let Body::History(panel) = &mut view.body {
            panel.show_feedback(scene, text)?;
        }
        Ok(())
    }

    fn preview_action(
        &mut self,
        action: PreviewAction,
        models: Models<'_>,
        now: Instant,
    ) -> Result<Input> {
        let preview = self.preview.as_ref().unwrap();
        if !preview.current(models.history) {
            self.dismiss_preview(models, now)?;
            return Ok(Input::Handled);
        }
        if !preview.view.buttons.iter().any(|b| b.action == action) {
            return Ok(Input::Handled);
        }
        let host = self.host.as_ref().unwrap();
        host.set_focused_element(Some(focus_id(action)))?;
        host.notify_invoked(focus_id(action));
        let command = match action {
            PreviewAction::Close => {
                self.dismiss_preview(models, now)?;
                return Ok(Input::Handled);
            }
            PreviewAction::Copy => HistoryAction::Copy(preview.row),
            PreviewAction::Send => HistoryAction::Send(preview.row),
        };
        Ok(Input::Target(Target::History(HistoryTarget::Action(
            command,
        ))))
    }

    pub(super) fn preview_input(
        &mut self,
        message: &MSG,
        models: Models<'_>,
        now: Instant,
    ) -> Result<Input> {
        let host = self.host.as_ref().unwrap();
        if let Some(event) = host.handle_focus_message(message)? {
            let preview = self.preview.as_mut().unwrap();
            let action = |id| {
                preview
                    .view
                    .buttons
                    .iter()
                    .find(|b| focus_id(b.action) == id)
                    .map(|b| b.action)
            };
            match event {
                FocusEvent::Activated(id) => {
                    if let Some(action) = action(id) {
                        return self.preview_action(action, models, now);
                    }
                }
                FocusEvent::Changed(id) => {
                    let hover = id.and_then(action);
                    preview.pressed = None;
                    preview
                        .view
                        .interact(&self.view.as_ref().unwrap().animator, hover, None)?;
                }
                FocusEvent::Consumed => {}
            }
            return Ok(Input::Handled);
        }
        match message.message {
            POPUP_SETTINGS_CHANGED => {
                let preview = self.preview.take().unwrap();
                host.scene()
                    .unwrap()
                    .content()
                    .Children()?
                    .Remove(&preview.view.root)?;
                self.policy = MotionPolicy::system();
                self.appearance.invalidate();
                self.render(models, now)?;
                self.open_preview(preview.row, models, now)?;
            }
            WM_MOUSEMOVE | WM_LBUTTONDOWN | WM_LBUTTONUP | WM_LBUTTONDBLCLK | WM_MOUSELEAVE => {
                if message.message == WM_MOUSELEAVE {
                    self.point = None;
                } else {
                    self.pointer_position(message);
                }
                let preview = self.preview.as_mut().unwrap();
                if let Some(point) = self.point {
                    preview.pointer(message, point, now)?;
                }
                let hover = self
                    .point
                    .filter(|_| preview.drag.is_none())
                    .and_then(|point| preview.view.hit(point));
                let action = click(&mut preview.pressed, message.message, hover);
                preview.view.interact(
                    &self.view.as_ref().unwrap().animator,
                    hover,
                    preview.pressed,
                )?;
                if let Some(action) = action {
                    return self.preview_action(action, models, now);
                }
            }
            WM_KEYDOWN if message.wParam.0 == usize::from(b'C') && control_down() => {
                if message.lParam.0 & (1 << 30) == 0 {
                    return self.preview_action(PreviewAction::Copy, models, now);
                }
            }
            WM_MOUSEWHEEL => {
                // Wheel coordinates are signed screen pixels, unlike WM_MOUSEMOVE.
                let mut pos = POINT {
                    x: i32::from(message.lParam.0 as i16),
                    y: i32::from((message.lParam.0 >> 16) as i16),
                };
                // SAFETY: pos is writable and hwnd is the live popup.
                if unsafe { windows::Win32::Graphics::Gdi::ScreenToClient(message.hwnd, &mut pos) }
                    .as_bool()
                {
                    let point = host.scene().unwrap().client_to_dips(pos);
                    let preview = self.preview.as_mut().unwrap();
                    if preview
                        .view
                        .zoom(point, Some((message.wParam.0 >> 16) as i16))?
                    {
                        preview.moved(now);
                    }
                }
            }
            WM_KEYDOWN => {}
            _ => return Ok(Input::Dispatch),
        }
        Ok(Input::Handled)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rapid_repeated_pans_do_not_prime_double_click_zoom() {
        let start = Vector2::new(300., 600.);
        let mut pan = PanGesture {
            last: start,
            dragged: false,
        };
        assert_eq!(pan.delta(Vector2::new(301., 599.)), None);
        assert!(!pan.dragged);
        assert_eq!(
            pan.delta(Vector2::new(300., 300.)),
            Some(Vector2::new(0., -300.))
        );
        assert!(pan.dragged);
        assert_eq!(pan.delta(start), Some(Vector2::new(0., 300.)));
        assert!(pan.dragged);
    }

    #[test]
    fn preview_click_requires_press_and_release_on_the_same_action() {
        let key = |key: u16| MSG {
            message: WM_KEYDOWN,
            wParam: WPARAM(key.into()),
            ..Default::default()
        };
        assert!(escape(&key(VK_ESCAPE.0)));
        assert!(!escape(&key(VK_DELETE.0)));
        let mut pressed = None;
        for action in [
            PreviewAction::Copy,
            PreviewAction::Send,
            PreviewAction::Close,
        ] {
            let hover = Some(action);
            assert_eq!(click(&mut pressed, WM_LBUTTONUP, hover), None);
            click(&mut pressed, WM_LBUTTONDOWN, hover);
            assert_eq!(click(&mut pressed, WM_LBUTTONUP, None), None);
            click(&mut pressed, WM_LBUTTONDOWN, hover);
            click(&mut pressed, WM_MOUSELEAVE, None);
            assert_eq!(click(&mut pressed, WM_LBUTTONUP, hover), None);
            click(&mut pressed, WM_LBUTTONDOWN, hover);
            assert_eq!(click(&mut pressed, WM_LBUTTONUP, hover), hover);
            click(&mut pressed, WM_LBUTTONDBLCLK, hover);
            assert_eq!(click(&mut pressed, WM_LBUTTONUP, hover), None);
        }
        click(&mut pressed, WM_LBUTTONDOWN, Some(PreviewAction::Copy));
        assert_eq!(
            click(&mut pressed, WM_LBUTTONUP, Some(PreviewAction::Send)),
            None
        );
    }

    #[test]
    fn missing_wrong_or_corrupt_payload_cannot_be_previewed() {
        for clip in [
            None,
            Some(StoredClip::Text("hello".into())),
            Some(StoredClip::Image(vec![0; 48])),
        ] {
            assert!(original(clip, (800, 600)).is_none());
        }
    }

    #[test]
    fn preview_reads_original_pixels_at_viewer_resolution() {
        let image = BgraImage::from_bgra(640, 320, vec![255; 640 * 320 * 4]).unwrap();
        let bytes = copiago_win::image::encode_png(&image).unwrap();
        let decoded = original(Some(StoredClip::Image(bytes)), (480, 480)).unwrap();
        assert_eq!(decoded.0.dimensions(), (480, 240));
        assert_eq!(decoded.1, [640, 320]);
    }
}

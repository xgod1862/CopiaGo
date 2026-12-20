//! Keep the history scene mounted, but route input and accessibility exclusively
//! to the preview. Only explicit commands can copy or send the current image.
use super::*;
use crate::gui::{Host, images::Operation};
use copiago_core::history::{History, StoredClip};
use copiago_ui::{
    history::HistoryRowId,
    panel::preview::{Preview, PreviewAction, pixel_limit},
};
use copiago_win::image::{BgraImage, decode_preview};
use windows::Win32::UI::Input::KeyboardAndMouse::VK_ESCAPE;

fn focus_id(action: PreviewAction) -> FocusId {
    FocusId(u64::MAX - action as u64)
}

pub(super) struct ImagePreview {
    pub(super) row: HistoryRowId,
    revision: u64,
    view: Preview,
    pressed: Option<PreviewAction>,
}

#[derive(Clone, Copy)]
pub(super) struct PreviewRequest {
    row: HistoryRowId,
    revision: u64,
    limit: (u32, u32),
    submitted: bool,
}

impl Host<'_> {
    pub(in crate::gui) fn prepare_preview(&mut self) {
        let Some(request) = self.popup.loading_preview.as_mut() else {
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
            move || {
                original(
                    History::new(&data_dir).get(request.row.id).ok().flatten(),
                    request.limit,
                )
            },
            move |host, picture, _| {
                if let Err(error) = host.popup.finish_preview(&host.history_page, picture) {
                    host.render_failed(error);
                }
            },
        );
    }
}

impl ImagePreview {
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

fn original(clip: Option<StoredClip>, limit: (u32, u32)) -> Option<BgraImage> {
    let StoredClip::Image(bytes) = clip? else {
        return None;
    };
    decode_preview(&bytes, limit.0, limit.1).ok()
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

    fn finish_preview(&mut self, history: &HistoryPage, picture: Option<BgraImage>) -> Result<()> {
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
        let view = if let Some(picture) = picture {
            let (w, h) = picture.dimensions();
            Preview::new(
                scene,
                available,
                language,
                row.source,
                Some((w, h, picture.pixels())),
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
            view,
            pressed: None,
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
                let hover = self.point.and_then(|point| preview.view.hit(point));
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
            WM_KEYDOWN | WM_MOUSEWHEEL => {}
            _ => return Ok(Input::Dispatch),
        }
        Ok(Input::Handled)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
        assert_eq!(decoded.dimensions(), (480, 240));
    }
}

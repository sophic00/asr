use std::sync::mpsc::Sender;

use ksni::blocking::{Handle, TrayMethods};
use ksni::{Icon, MenuItem, Status, ToolTip};

use crate::config::TrayMode;
use crate::daemon::Cmd;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TrayState {
    Idle,
    Recording,
    Processing,
}

struct DictateTray {
    state: TrayState,
    cmd_tx: Sender<Cmd>,
}

impl ksni::Tray for DictateTray {
    fn id(&self) -> String {
        "tinyasr-dictate".into()
    }

    fn status(&self) -> Status {
        match self.state {
            TrayState::Idle => Status::Passive,
            TrayState::Recording | TrayState::Processing => Status::Active,
        }
    }

    fn title(&self) -> String {
        match self.state {
            TrayState::Idle => "TinyASR Dictate".into(),
            TrayState::Recording => "Recording...".into(),
            TrayState::Processing => "Transcribing...".into(),
        }
    }

    fn tool_tip(&self) -> ToolTip {
        let description = match self.state {
            TrayState::Idle => "Idle — press Ctrl+Space to dictate",
            TrayState::Recording => "Listening — press Ctrl+Space to finish & paste",
            TrayState::Processing => "Transcribing speech...",
        };
        ToolTip {
            title: "TinyASR Dictate".into(),
            description: description.into(),
            ..Default::default()
        }
    }

    fn icon_pixmap(&self) -> Vec<Icon> {
        vec![draw_icon(self.state)]
    }

    fn activate(&mut self, _x: i32, _y: i32, _xdg_token: Option<String>) {
        if self.state != TrayState::Processing {
            let _ = self.cmd_tx.send(Cmd::Toggle);
        }
    }

    fn menu(&self) -> Vec<MenuItem<Self>> {
        use ksni::menu::StandardItem;
        let mut items: Vec<MenuItem<Self>> = Vec::new();

        let status_label = match self.state {
            TrayState::Idle => "Status: Idle",
            TrayState::Recording => "Status: Recording...",
            TrayState::Processing => "Status: Transcribing...",
        };
        items.push(
            StandardItem {
                label: status_label.into(),
                enabled: false,
                ..Default::default()
            }
            .into(),
        );
        items.push(MenuItem::Separator);

        match self.state {
            TrayState::Idle => {
                items.push(
                    StandardItem {
                        label: "Start dictation".into(),
                        activate: Box::new(|this: &mut Self, _| {
                            let _ = this.cmd_tx.send(Cmd::Toggle);
                        }),
                        ..Default::default()
                    }
                    .into(),
                );
            }
            TrayState::Recording => {
                items.push(
                    StandardItem {
                        label: "Stop & paste".into(),
                        activate: Box::new(|this: &mut Self, _| {
                            let _ = this.cmd_tx.send(Cmd::Toggle);
                        }),
                        ..Default::default()
                    }
                    .into(),
                );
                items.push(
                    StandardItem {
                        label: "Cancel".into(),
                        activate: Box::new(|this: &mut Self, _| {
                            let _ = this.cmd_tx.send(Cmd::Cancel);
                        }),
                        ..Default::default()
                    }
                    .into(),
                );
            }
            TrayState::Processing => {}
        }

        items.push(MenuItem::Separator);
        items.push(
            StandardItem {
                label: "Quit".into(),
                icon_name: "application-exit".into(),
                activate: Box::new(|this: &mut Self, _| {
                    let _ = this.cmd_tx.send(Cmd::Quit);
                }),
                ..Default::default()
            }
            .into(),
        );
        items
    }
}

pub struct TrayController {
    mode: TrayMode,
    cmd_tx: Sender<Cmd>,
    handle: Option<Handle<DictateTray>>,
}

impl TrayController {
    pub fn new(mode: TrayMode, cmd_tx: Sender<Cmd>) -> Self {
        let mut ctrl = Self {
            mode,
            cmd_tx,
            handle: None,
        };
        if mode == TrayMode::Always {
            ctrl.ensure_spawned(TrayState::Idle);
        }
        ctrl
    }

    pub fn set_state(&mut self, state: TrayState) {
        match self.mode {
            TrayMode::Off => {}
            TrayMode::Always => {
                if let Some(h) = &self.handle {
                    h.update(move |t| t.state = state);
                } else {
                    self.ensure_spawned(state);
                }
            }
            TrayMode::WhenActive => match state {
                TrayState::Idle => {
                    if let Some(h) = self.handle.take() {
                        h.shutdown();
                    }
                }
                active => {
                    if let Some(h) = &self.handle {
                        h.update(move |t| t.state = active);
                    } else {
                        self.ensure_spawned(active);
                    }
                }
            },
        }
    }

    fn ensure_spawned(&mut self, state: TrayState) {
        let tray = DictateTray {
            state,
            cmd_tx: self.cmd_tx.clone(),
        };
        match tray.spawn() {
            Ok(h) => self.handle = Some(h),
            Err(e) => eprintln!("tray: failed to spawn StatusNotifierItem: {e}"),
        }
    }
}

impl Drop for TrayController {
    fn drop(&mut self) {
        if let Some(h) = self.handle.take() {
            h.shutdown();
        }
    }
}

/// Draw a crisp 22x22 ARGB32 icon (network byte order) with zero image asset files.
fn draw_icon(state: TrayState) -> Icon {
    const SIZE: i32 = 22;
    let mut data = vec![0u8; (SIZE * SIZE * 4) as usize];
    let center = (SIZE as f32 - 1.0) / 2.0;

    let (bg_r, bg_g, bg_b) = match state {
        TrayState::Idle => (110u8, 120u8, 135u8),
        TrayState::Recording => (224u8, 58u8, 58u8),
        TrayState::Processing => (230u8, 152u8, 34u8),
    };

    for y in 0..SIZE {
        for x in 0..SIZE {
            let dx = x as f32 - center;
            let dy = y as f32 - center;
            let dist = (dx * dx + dy * dy).sqrt();
            let idx = ((y * SIZE + x) * 4) as usize;

            // Smooth anti-aliased outer badge circle.
            let outer_a = clamp01(10.0 - dist);
            if outer_a <= 0.0 {
                continue;
            }

            // Inner minimalist glyph: white mic capsule (recording), dots (processing),
            // or hollow ring (idle).
            let glyph_a = match state {
                TrayState::Recording => {
                    // Rounded mic capsule centered slightly above middle + stem + base arc.
                    let cap_y = dy.clamp(-3.2, 0.2);
                    let cap_dist = (dx * dx + (dy - cap_y) * (dy - cap_y)).sqrt();
                    let capsule = clamp01(2.5 - cap_dist);
                    let stem = if dy >= 2.2 && dy <= 5.2 {
                        clamp01(0.95 - dx.abs())
                    } else {
                        0.0
                    };
                    let base = if (dy - 5.2).abs() <= 0.95 && dx.abs() <= 2.6 {
                        clamp01(0.95 - (dy - 5.2).abs())
                    } else {
                        0.0
                    };
                    capsule.max(stem).max(base)
                }
                TrayState::Processing => {
                    let mut m = 0.0f32;
                    for cx in [-4.5f32, 0.0, 4.5] {
                        let d = ((dx - cx) * (dx - cx) + dy * dy).sqrt();
                        m = m.max(clamp01(1.9 - d));
                    }
                    m
                }
                TrayState::Idle => {
                    let ring = (dist - 5.0).abs();
                    clamp01(1.2 - ring)
                }
            };

            let r = lerp(bg_r as f32, 255.0, glyph_a) as u8;
            let g = lerp(bg_g as f32, 255.0, glyph_a) as u8;
            let b = lerp(bg_b as f32, 255.0, glyph_a) as u8;
            let a = (outer_a * 255.0) as u8;

            data[idx] = a;
            data[idx + 1] = r;
            data[idx + 2] = g;
            data[idx + 3] = b;
        }
    }

    Icon {
        width: SIZE,
        height: SIZE,
        data,
    }
}

fn clamp01(v: f32) -> f32 {
    v.clamp(0.0, 1.0)
}

fn lerp(a: f32, b: f32, t: f32) -> f32 {
    a + (b - a) * t
}

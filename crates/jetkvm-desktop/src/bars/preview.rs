//! Draws every theme in its states to image files, to look at without a computer that is shown.

use std::path::Path;
use std::time::Duration;

use color_eyre::eyre;
use egui::{Color32, Context, Pos2, RawInput, Rect, Vec2, vec2};
use egui_wgpu::{Renderer, ScreenDescriptor};
use jetkvm_desktop_offscreen::{Gpu, Target};
use jetkvm_desktop_video::{FrameSize, Viewport};
use strum::VariantArray as _;

use super::camera;
use super::layer::{Drawing, Paint};
use super::{Display, Facts, Jetkvm, Layer, Numbers, Place, Stopped, Theme};
use crate::measure::{Latency, Part};
use crate::side::{hero, theme};
use crate::tasks::Tasks;
use crate::verdict::Verdict;
use crate::{UserEvent, WindowGone, WindowProxy};

/// The states that are drawn, as the prototype had them.
#[derive(Debug, Clone, Copy, PartialEq, Eq, strum::VariantArray)]
pub enum State {
    Well,
    Slow,
    Bad,
    Silent,
    Reconnecting,
    Microphone,
    ThroughJetkvm,
    EncodeUnknown,
}

impl State {
    pub fn facts(self) -> Facts {
        let well = Numbers {
            latency: Latency {
                encode: Some(7.0),
                network: 8.0,
                decode: 8.0,
            },
            frames: 60.0,
            loss: Some(0.0),
            rate: Some(27.0),
        };
        let numbers = match self {
            Self::Well | Self::Microphone => Ok(well),
            Self::Slow => Ok(Numbers {
                latency: Latency {
                    network: 50.0,
                    decode: 9.0,
                    ..well.latency
                },
                frames: 46.0,
                loss: Some(1.2),
                rate: Some(12.0),
            }),
            Self::Bad => Ok(Numbers {
                latency: Latency {
                    network: 114.0,
                    decode: 9.0,
                    ..well.latency
                },
                frames: 24.0,
                loss: Some(3.4),
                rate: Some(5.0),
            }),
            Self::Silent => Err(Stopped::Silent(5)),
            Self::Reconnecting => Err(Stopped::Reconnecting),
            Self::ThroughJetkvm => Ok(Numbers {
                latency: Latency {
                    network: 9.0,
                    decode: 9.0,
                    ..well.latency
                },
                rate: Some(24.0),
                ..well
            }),
            Self::EncodeUnknown => Ok(Numbers {
                latency: Latency {
                    encode: None,
                    network: 7.0,
                    ..well.latency
                },
                rate: Some(14.0),
                ..well
            }),
        };
        Facts {
            name: "workbench".into(),
            jetkvm: match self {
                Self::ThroughJetkvm => Jetkvm::Passes,
                Self::EncodeUnknown => Jetkvm::Encodes,
                _ => Jetkvm::Aside,
            },
            size: if self == Self::EncodeUnknown {
                [1920, 1080]
            } else {
                [3840, 2160]
            },
            numbers,
            verdict: match self {
                Self::Slow => Verdict::Slow(Part::Network),
                Self::Bad => Verdict::Bad(Part::Network),
                _ => Verdict::Good,
            },
            microphone: self == Self::Microphone,
        }
    }
}

/// Which side of the picture is free, and how thick the bar there is.
#[derive(Debug, Clone, Copy)]
pub enum Free {
    Below(f32),
    Beside(f32),
}

impl Free {
    /// Returns a screen of `size` at `corner`, whose bar is where `theme` has it.
    pub fn place(self, theme: Theme, corner: egui::Pos2, size: Vec2) -> Place {
        let screen = Rect::from_min_size(corner, size);
        let mut picture = screen;
        match self {
            Self::Below(thickness) => picture.max.y -= thickness,
            Self::Beside(thickness) if theme == Theme::Terminal => picture.min.x += thickness,
            Self::Beside(thickness) => picture.max.x -= thickness,
        }
        Place {
            screen,
            picture,
            camera: None,
            is_looked_at: false,
        }
    }
}

pub fn themes() -> impl Iterator<Item = Theme> {
    Theme::VARIANTS
        .iter()
        .copied()
        .filter(|theme| *theme != Theme::Off)
}

/// Writes every theme beside a 4:3 and an ultrawide picture and beside a camera to `target/bars`.
#[test]
#[ignore = "draws on a GPU, for a person to look at"]
fn draw_the_bars() -> eyre::Result<()> {
    let directory = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/bars");
    std::fs::create_dir_all(&directory)?;
    let gpu = Gpu::new(wgpu::Features::empty())?;
    let format = wgpu::TextureFormat::Rgba8Unorm;
    let mut renderer = Renderer::new(&gpu.device, format, egui_wgpu::RendererOptions::default());
    let context = Context::default();
    theme::dress(&context);
    let runtime = tokio::runtime::Builder::new_current_thread().build()?;
    let mut tasks = Tasks::new(runtime.handle().clone());
    let (sender, events) = std::sync::mpsc::sync_channel(1);
    let window = WindowProxy::new(move |event| sender.send(event).map_err(|_| WindowGone));
    for (aspect, width, height) in [
        ("4x3", 1440, 1080),
        ("21x9", 3440, 1440),
        ("camera", 1512, 945),
    ] {
        let (screen, picture, camera, size) = if aspect == "camera" {
            let (screen, viewer, auxiliary) = camera::preview_areas();
            let areas = camera::areas(screen, viewer, 37.0, auxiliary, 1.0);
            (screen, viewer, areas, [1512, 982])
        } else {
            let screen = Rect::from_min_size(Pos2::ZERO, vec2(1920.0, 1080.0));
            let viewport =
                Viewport::fit(FrameSize { width, height }, screen.width(), screen.height());
            (
                screen,
                crate::hud::video_rect(viewport, 1.0),
                None,
                [1920, 1080],
            )
        };
        let [columns, rows] = size;
        let target = Target::new(&gpu, columns, rows, format);
        for theme in themes() {
            for (state, light, is_looked_at) in
                [(State::Well, "rest", false), (State::Bad, "bright", true)]
            {
                let mut layer = Layer::default();
                let place = Place {
                    screen,
                    picture,
                    camera,
                    is_looked_at,
                };
                let display = Display {
                    theme,
                    place,
                    scale: 1.0,
                    hint: false,
                };
                let facts = Facts {
                    size: [width, height],
                    ..state.facts()
                };
                layer.tell(Some(facts.clone()));
                assert!(layer.prepare(Some(display), &mut tasks, &window));
                let UserEvent::Bars(ready) = events.recv_timeout(Duration::from_secs(30))? else {
                    eyre::bail!("unexpected window event");
                };
                let changed = layer.take(*ready);
                assert_eq!(changed, theme != Theme::Alert || state == State::Bad);
                let camera_images = camera_textures(&context, &mut layer);
                layer.present(&context);
                // Presenting another picture with the same measurements starts no job.
                layer.tell(Some(facts));
                assert!(!layer.prepare(Some(display), &mut tasks, &window));
                let input = RawInput {
                    screen_rect: Some(screen),
                    ..RawInput::default()
                };
                let mut output = context.run_ui(input, |ui| {
                    ui.painter().rect_filled(screen, 0, Color32::BLACK);
                    hero::DARK.show(ui, picture);
                    layer.show(ui.ctx(), display);
                    for (rect, texture) in camera_images.iter().flatten() {
                        let uv = Rect::from_min_max(Pos2::ZERO, egui::pos2(1.0, 1.0));
                        ui.painter().image(texture.id(), *rect, uv, Color32::WHITE);
                    }
                });
                for (id, deltas) in &output.textures_delta.set {
                    for delta in deltas {
                        renderer.update_texture(&gpu.device, &gpu.queue, *id, delta);
                    }
                }
                output.textures_delta.clear();
                let name: &str = theme.into();
                let file = directory.join(format!("{}-{aspect}-{light}.png", name.to_lowercase()));
                let size = ScreenDescriptor {
                    size_in_pixels: size,
                    pixels_per_point: 1.0,
                };
                let jobs = context.tessellate(output.shapes, output.pixels_per_point);
                save(&gpu, &target, &mut renderer, &jobs, &size, &file)?;
            }
        }
    }
    Ok(())
}

fn camera_textures(
    context: &Context,
    layer: &mut Layer,
) -> [Option<(Rect, egui::TextureHandle)>; 2] {
    let Some(Paint { display, images }) = &mut layer.pending else {
        return [None, None];
    };
    if display.camera().is_none() {
        return [None, None];
    }
    images.each_mut().map(|drawing| {
        let Drawing { rect, pixels } = drawing.take()?;
        let texture = context.load_texture("camera bar", pixels, egui::TextureOptions::NEAREST);
        Some((rect, texture))
    })
}

fn save(
    gpu: &Gpu,
    target: &Target,
    renderer: &mut Renderer,
    jobs: &[egui::ClippedPrimitive],
    size: &ScreenDescriptor,
    file: &Path,
) -> Result<(), jetkvm_desktop_offscreen::Error> {
    let mut encoder = gpu
        .device
        .create_command_encoder(&wgpu::CommandEncoderDescriptor::default());
    let commands = renderer.update_buffers(&gpu.device, &gpu.queue, &mut encoder, jobs, size);
    gpu.queue.submit(commands);
    renderer.render(
        &mut target.pass(&mut encoder, None).forget_lifetime(),
        jobs,
        size,
    );
    target.save(gpu, encoder, file)
}

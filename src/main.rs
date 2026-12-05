#![cfg_attr(target_os = "windows", windows_subsystem = "windows")]

use std::{
    array,
    collections::VecDeque,
    path::{Path, PathBuf},
    sync::mpsc::{self, Receiver, TryRecvError},
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Mutex,
    },
    thread,
    time::Duration,
};

use eframe::egui::{
    self, Align2, Color32, CornerRadius, FontData, FontDefinitions, FontFamily, FontId,
    Mesh, Painter, Pos2, Rect, Sense, Shape, Stroke, StrokeKind, Vec2, ViewportCommand,
    WindowLevel,
};
use nvml_wrapper::{enum_wrappers::device::TemperatureSensor, Nvml};
use sysinfo::System;
use serde::{Deserialize, Serialize};

mod osd;
#[cfg(windows)]
mod fps;
#[cfg(windows)]
mod gpu_vendors;
mod sensors;
#[cfg(windows)]
mod tray;

fn app_icon() -> egui::IconData {
    let image = image::load_from_memory(include_bytes!("../assets/performans.png"))
        .expect("embedded Performans icon").into_rgba8();
    egui::IconData { width: image.width(), height: image.height(), rgba: image.into_raw() }
}

const WIDTH: f32 = 340.0;
const HEIGHT: f32 = 280.0;
const POINTS: usize = 60;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
struct Appearance {
    background: [u8; 4],
    primary: [u8; 4],
    secondary: [u8; 4],
    accent: [u8; 4],
    font_scale: f32,
    dimming: f32,
    image_path: Option<PathBuf>,
    osd: osd::OsdSettings,
}

impl Default for Appearance {
    fn default() -> Self {
        Self {
            background: [30, 30, 30, 255],
            primary: [247, 247, 247, 255],
            secondary: [152, 152, 152, 255],
            accent: [0, 120, 212, 255],
            font_scale: 1.0,
            dimming: 0.55,
            image_path: None,
            osd: osd::OsdSettings::default(),
        }
    }
}

impl Appearance {
    fn load(path: &Path) -> (Self, Option<String>) {
        match std::fs::read(path) {
            Ok(bytes) => match serde_json::from_slice::<Self>(&bytes) {
                Ok(mut config) => {
                    config.font_scale = config.font_scale.clamp(0.85, 1.15);
                    config.dimming = config.dimming.clamp(0.0, 1.0);
                    config.osd.sanitize();
                    (config, None)
                }
                Err(_) => (Self::default(), Some("Ayar dosyası okunamadı; varsayılanlar yüklendi.".into())),
            },
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => (Self::default(), None),
            Err(_) => (Self::default(), Some("Ayar dosyasına erişilemedi.".into())),
        }
    }

    fn save(&self, path: &Path) -> Result<(), String> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
        }
        let bytes = serde_json::to_vec_pretty(self).map_err(|e| e.to_string())?;
        // Geçici dosya aynı klasörde: yazma yarıda kesilirse önceki ayar korunur.
        let tmp = path.with_extension("json.tmp");
        std::fs::write(&tmp, bytes).map_err(|e| e.to_string())?;
        std::fs::rename(&tmp, path).map_err(|e| e.to_string())
    }

    fn main_color(&self) -> Color32 { rgba(self.primary) }
    fn muted_color(&self) -> Color32 { rgba(self.secondary) }
    fn accent_color(&self) -> Color32 { rgba(self.accent) }
}

fn rgba([r, g, b, a]: [u8; 4]) -> Color32 {
    Color32::from_rgba_unmultiplied(r, g, b, a)
}

fn config_path() -> PathBuf {
    std::env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir)
        .join("PerformansIzleyici")
        .join("config.json")
}

enum ImageResult {
    Loaded(PathBuf, egui::ColorImage),
    Cancelled,
    Failed(String),
}

fn decode_background(path: &Path) -> Result<egui::ColorImage, String> {
    let mut reader = image::ImageReader::open(path)
        .map_err(|e| e.to_string())?
        .with_guessed_format()
        .map_err(|e| e.to_string())?;
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(8192);
    limits.max_image_height = Some(8192);
    limits.max_alloc = Some(128 * 1024 * 1024);
    reader.limits(limits);
    let image = reader.decode().map_err(|e| e.to_string())?;
    prepare_background(image)
}

fn prepare_background(image: image::DynamicImage) -> Result<egui::ColorImage, String> {
    // Yüksek DPI için 2x çözünürlük yeterli; görüntüyü önce merkezden kırp.
    let (width, height) = (image.width(), image.height());
    let target_w = (WIDTH * 2.0) as u32;
    let target_h = (HEIGHT * 2.0) as u32;
    if width == 0 || height == 0 {
        return Err("Boş resim".into());
    }
    let (crop_w, crop_h) = if u64::from(width) * u64::from(target_h)
        > u64::from(height) * u64::from(target_w)
    {
        ((height * target_w / target_h).max(1), height)
    } else {
        (width, (width * target_h / target_w).max(1))
    };
    let pixels = image
        .crop_imm((width - crop_w) / 2, (height - crop_h) / 2, crop_w, crop_h)
        .resize_exact(target_w, target_h, image::imageops::FilterType::Triangle)
        .to_rgba8();
    Ok(egui::ColorImage::from_rgba_unmultiplied(
        [target_w as usize, target_h as usize],
        pixels.as_raw(),
    ))
}

// Dosya seçimi ve resim çözümleme ölçüm ve arayüz thread'lerini bekletmez.
fn background_job(ctx: egui::Context, existing: Option<PathBuf>) -> Receiver<ImageResult> {
    let (tx, rx) = mpsc::channel();
    thread::spawn(move || {
        let path = existing.or_else(|| {
            rfd::FileDialog::new()
                .set_title("Arka plan resmi seç")
                .add_filter("Resimler", &["png", "jpg", "jpeg", "webp"])
                .pick_file()
        });
        let result = match path {
            None => ImageResult::Cancelled,
            Some(path) => match decode_background(&path) {
                Ok(image) => ImageResult::Loaded(path, image),
                Err(_) => ImageResult::Failed("Resim açılamadı. Dosyayı ve boyutunu kontrol edin.".into()),
            },
        };
        let _ = tx.send(result);
        ctx.request_repaint();
    });
    rx
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Metric {
    Cpu,
    Gpu,
    Vram,
    Ram,
    Fps,
}

impl Metric {
    const ALL: [Self; 5] = [Self::Cpu, Self::Gpu, Self::Vram, Self::Ram, Self::Fps];

    fn index(self) -> usize {
        match self {
            Self::Cpu => 0,
            Self::Gpu => 1,
            Self::Vram => 2,
            Self::Ram => 3,
            Self::Fps => 4,
        }
    }

    fn title(self) -> &'static str {
        match self {
            Self::Cpu => "CPU",
            Self::Gpu => "GPU",
            Self::Vram => "VRAM",
            Self::Ram => "RAM",
            Self::Fps => "FPS",
        }
    }
}

#[derive(Clone, Default)]
struct Telemetry {
    cpu: f32,
    cpu_ghz: f32,
    gpu: f32,
    gpu_available: bool,
    gpu_name: String,
    gpu_temp: Option<u32>,
    gpu_mhz: Option<u32>,
    cpu_temp: Option<f32>,
    acpi_temp: Option<f32>,
    cpu_cores: Vec<f32>,
    physical_core_temps: Vec<(String, f32)>,
    ram: f32,
    ram_used: f64,
    ram_total: f64,
    vram: f32,
    vram_used: f64,
    vram_available: bool,
    local_vram: Option<f64>,
    vram_total: f64,
    fps: Option<f32>,
    frame_ms: Option<f32>,
}

impl Telemetry {
    fn value(&self, metric: Metric) -> f32 {
        match metric {
            Metric::Cpu => self.cpu,
            Metric::Gpu => self.gpu,
            Metric::Vram => self.vram,
            Metric::Ram => self.ram,
            Metric::Fps => self.fps.unwrap_or(0.0),
        }
    }

    fn secondary(&self, metric: Metric) -> String {
        match metric {
            Metric::Cpu => match self.cpu_temp {
                Some(t) => format!("{:.2} GHz  •  {t:.0} °C", self.cpu_ghz),
                None => format!("{:.2} GHz", self.cpu_ghz),
            },
            Metric::Gpu => {
                let name = if self.gpu_name.is_empty() { "Grafik işlemcisi" } else { &self.gpu_name };
                match self.gpu_temp {
                    Some(temp) => format!("{name}  •  {temp} °C"),
                    None => name.to_owned(),
                }
            },
            Metric::Vram if self.vram_available && self.vram_total > 0.0 => {
                format!("{:.1} / {:.1} GB", self.vram_used, self.vram_total)
            }
            Metric::Vram if self.vram_available => format!("{:.1} GB kullanılıyor", self.vram_used),
            Metric::Vram if self.vram_total > 0.0 => format!("{:.1} GB toplam", self.vram_total),
            Metric::Vram => self.local_vram.map_or_else(|| "Ayrılmış bellek ölçülemedi".into(), |v| format!("Performans: {v:.2} GB")),
            Metric::Ram => format!("{:.1} / {:.1} GB", self.ram_used, self.ram_total),
            Metric::Fps => self.frame_ms.map_or_else(|| "Oyun ölçümü bulunamadı".to_owned(), |ms| format!("{ms:.1} ms • Present")),
        }
    }

    fn available(&self, metric: Metric) -> bool {
        match metric {
            Metric::Gpu => self.gpu_available,
            Metric::Vram => self.vram_available && self.vram_total > 0.0,
            Metric::Fps => self.fps.is_some(),
            _ => true,
        }
    }
}

struct SharedSamples {
    current: Telemetry,
    history: [VecDeque<f32>; 5],
    revision: u64,
}

impl Default for SharedSamples {
    fn default() -> Self {
        Self {
            current: Telemetry::default(),
            history: array::from_fn(|_| VecDeque::with_capacity(POINTS)),
            revision: 0,
        }
    }
}

impl SharedSamples {
    fn push(&mut self, values: Telemetry) {
        for metric in Metric::ALL {
            let history = &mut self.history[metric.index()];
            if history.len() == POINTS {
                history.pop_front();
            }
            history.push_back(if metric == Metric::Fps { values.fps.unwrap_or(0.0).max(0.0) } else { values.value(metric).clamp(0.0, 100.0) });
        }
        self.current = values;
        self.revision = self.revision.wrapping_add(1);
    }
}

struct GpuSampler {
    nvml: Option<Nvml>,
    #[cfg(target_os = "windows")]
    pdh: Option<pdh::PdhSampler>,
    #[cfg(windows)]
    adapter: Option<pdh::Adapter>,
    #[cfg(windows)]
    amd: Option<gpu_vendors::AmdAdl>,
    #[cfg(windows)]
    intel: Option<gpu_vendors::IntelIgcl>,
}

impl GpuSampler {
    fn new() -> Self {
        Self {
            nvml: Nvml::init().ok(),
            #[cfg(target_os = "windows")]
            pdh: pdh::PdhSampler::new(),
            #[cfg(windows)]
            adapter: pdh::Adapter::select(),
            #[cfg(windows)]
            amd: gpu_vendors::AmdAdl::new(),
            #[cfg(windows)]
            intel: gpu_vendors::IntelIgcl::new(),
        }
    }

    fn sample(&mut self, values: &mut Telemetry) {
        #[cfg(windows)]
        if let Some(adapter) = &self.adapter {
            values.gpu_name = adapter.name.clone();
            values.vram_total = gib(adapter.total);
            values.local_vram = adapter.local_usage().map(gib);
            if let Some(pdh) = &mut self.pdh {
                let sample = pdh.sample(&adapter.key);
                if let Some(usage) = sample.utilization {
                    values.gpu = usage;
                    values.gpu_available = true;
                }
                if let Some(used) = sample.memory_used {
                    values.vram_used = gib(used);
                    values.vram_available = true;
                }
                let (temp, clock) = adapter.sensors(sample.node);
                values.gpu_temp = temp;
                values.gpu_mhz = clock;
            }
        }
        if let Some(nvml) = &self.nvml {
            let device = (0..nvml.device_count().unwrap_or(0)).filter_map(|i| nvml.device_by_index(i).ok())
                .find(|device| {
                    #[cfg(windows)]
                    if let Some(adapter) = &self.adapter {
                        return adapter.vendor == 0x10de && device.name().is_ok_and(|n| n.trim().eq_ignore_ascii_case(adapter.name.trim()));
                    }
                    true
                });
            if let Some(device) = device {
                if let Ok(name) = device.name() { values.gpu_name = name; }
                if let Ok(utilization) = device.utilization_rates() {
                    values.gpu = utilization.gpu as f32;
                    values.gpu_available = true;
                }
                if let Ok(memory) = device.memory_info() {
                    values.vram_used = gib(memory.used);
                    values.vram_total = gib(memory.total);
                    values.vram_available = true;
                }
                values.gpu_temp = device.temperature(TemperatureSensor::Gpu).ok().or(values.gpu_temp);
                values.gpu_mhz = device.clock_info(nvml_wrapper::enum_wrappers::device::Clock::Graphics).ok().or(values.gpu_mhz);
            }
        }
        #[cfg(windows)]
        if let Some(adapter) = &self.adapter {
            if adapter.vendor == 0x1002 {
                if let Some(amd) = &self.amd {
                    let r = amd.sample();
                    if let Some(usage) = r.usage {
                        values.gpu = usage;
                        values.gpu_available = true;
                    }
                    values.gpu_temp = r.temp.or(values.gpu_temp);
                    values.gpu_mhz = r.mhz.or(values.gpu_mhz);
                }
            } else if adapter.vendor == 0x8086 {
                if let Some(intel) = &self.intel {
                    let r = intel.sample();
                    if let Some(usage) = r.usage {
                        values.gpu = usage;
                        values.gpu_available = true;
                    }
                    values.gpu_temp = r.temp.or(values.gpu_temp);
                    values.gpu_mhz = r.mhz.or(values.gpu_mhz);
                }
            }
        }
        values.vram = percent(values.vram_used, values.vram_total);
    }
}

fn gib(bytes: u64) -> f64 {
    bytes as f64 / 1024.0_f64.powi(3)
}

fn percent(used: f64, total: f64) -> f32 {
    if total > 0.0 {
        ((used / total) * 100.0).clamp(0.0, 100.0) as f32
    } else {
        0.0
    }
}

fn spawn_sampler(shared: Arc<Mutex<SharedSamples>>, context: egui::Context, live: Arc<AtomicBool>,
    osd_enabled: Arc<AtomicBool>, fps_enabled: Arc<AtomicBool>) -> thread::JoinHandle<()> {
    thread::spawn(move || {
        let Ok(mut system) = System::new() else {
            return;
        };
        system.refresh_cpu_usage(); // İlk çağrı bir sonraki örnek için temel oluşturur.
        let mut gpu = GpuSampler::new();
        #[cfg(windows)]
        let mut fps = fps::FpsSampler::new();
        #[cfg(windows)]
        let mut sensors = sensors::SensorSampler::new();

        while live.load(Ordering::Relaxed) {
            // Uyku, 1 saniyelik ölçümleri ve düşük boşta CPU kullanımını sağlar.
            thread::park_timeout(Duration::from_secs(1));
            if !live.load(Ordering::Relaxed) {
                break;
            }

            system.refresh_cpu_usage();
            system.refresh_cpu_frequency();
            system.refresh_memory();

            let total_ram = gib(system.total_memory());
            let used_ram = gib(system.used_memory());
            let frequencies = system.cpus();
            let average_mhz = if frequencies.is_empty() {
                0.0
            } else {
                frequencies.iter().map(|cpu| cpu.frequency() as f32).sum::<f32>()
                    / frequencies.len() as f32
            };

            let mut sample = Telemetry {
                cpu: system.global_cpu_usage().clamp(0.0, 100.0),
                cpu_ghz: average_mhz / 1_000.0,
                ram: percent(used_ram, total_ram),
                ram_used: used_ram,
                ram_total: total_ram,
                cpu_cores: frequencies.iter().map(|cpu| cpu.usage().clamp(0.0, 100.0)).collect(),
                ..Telemetry::default()
            };
            gpu.sample(&mut sample);
            #[cfg(windows)]
            {
                if let Some((rate, ms)) = fps.sample(fps_enabled.load(Ordering::Relaxed)) {
                    sample.fps = Some(rate);
                    sample.frame_ms = Some(ms);
                }
                let extra = sensors.sample(osd_enabled.load(Ordering::Relaxed), &sample.gpu_name);
                sample.cpu_temp = extra.cpu_temp;
                sample.acpi_temp = extra.acpi_temp;
                sample.physical_core_temps = extra.physical_core_temps;
                sample.gpu_temp = sample.gpu_temp.or(extra.gpu_temp);
                sample.gpu_mhz = sample.gpu_mhz.or(extra.gpu_mhz);
            }

            // Kilit yalnızca hazır sonuçlar yazılırken tutulur.
            if let Ok(mut data) = shared.lock() {
                data.push(sample);
            }
            context.request_repaint_of(egui::ViewportId::ROOT);
            if osd_enabled.load(Ordering::Relaxed) {
                context.request_repaint_of(egui::ViewportId::from_hash_of("game_osd"));
            }
        }
    })
}

struct PerformanceApp {
    shared: Arc<Mutex<SharedSamples>>,
    live: Arc<AtomicBool>,
    sampler_thread: Option<thread::JoinHandle<()>>,
    snapshot: SharedSamples,
    last_revision: u64,
    selected: Metric,
    pinned: bool,
    appearance: Appearance,
    saved_appearance: Appearance,
    config_path: PathBuf,
    background_texture: Option<egui::TextureHandle>,
    image_job: Option<Receiver<ImageResult>>,
    settings_open: bool,
    settings_tab: usize,
    notice: Option<String>,
    osd_panel_open: bool,
    osd_enabled: Arc<AtomicBool>,
    fps_enabled: Arc<AtomicBool>,
    #[cfg(windows)]
    tray: Option<tray::Tray>,
    hidden: bool,
    exiting: bool,
}

impl PerformanceApp {
    fn new(cc: &eframe::CreationContext<'_>) -> Self {
        install_windows_font(&cc.egui_ctx);
        cc.egui_ctx.set_visuals(egui::Visuals::dark());

        let shared = Arc::new(Mutex::new(SharedSamples::default()));
        let live = Arc::new(AtomicBool::new(true));
        let config_path = config_path();
        let (appearance, notice) = Appearance::load(&config_path);
        let osd_enabled = Arc::new(AtomicBool::new(appearance.osd.enabled));
        let fps_enabled = Arc::new(AtomicBool::new(appearance.osd.enabled && appearance.osd.fps));
        let sampler_thread = spawn_sampler(shared.clone(), cc.egui_ctx.clone(), live.clone(), osd_enabled.clone(), fps_enabled.clone());
        let image_job = appearance.image_path.clone().map(|path| {
            background_job(cc.egui_ctx.clone(), Some(path))
        });
        #[cfg(windows)]
        let tray = tray::Tray::new(&cc.egui_ctx).ok();

        Self {
            shared,
            live,
            sampler_thread: Some(sampler_thread),
            snapshot: SharedSamples::default(),
            last_revision: 0,
            selected: Metric::Cpu,
            pinned: false,
            saved_appearance: appearance.clone(),
            appearance,
            config_path,
            background_texture: None,
            image_job,
            settings_open: false,
            settings_tab: 0,
            notice,
            osd_panel_open: false,
            osd_enabled,
            fps_enabled,
            #[cfg(windows)]
            tray,
            hidden: false,
            exiting: false,
        }
    }

    fn can_hide(&self) -> bool {
        #[cfg(windows)]
        { self.tray.as_ref().is_some_and(tray::Tray::ensure_registered) }
        #[cfg(not(windows))]
        { false }
    }

    fn hide_to_tray(&mut self, ctx: &egui::Context) {
        self.hidden = true;
        self.osd_panel_open = false;
        self.settings_open = false;
        self.save_appearance();
        ctx.send_viewport_cmd(ViewportCommand::Visible(false));
        if self.appearance.osd.enabled {
            ctx.send_viewport_cmd(ViewportCommand::RequestPaintWhileHidden);
        }
    }

    fn sync_latest(&mut self) {
        // UI üzerinde Mutex::lock kullanmayarak çizimi hiçbir zaman bloke etmeyiz.
        if let Ok(state) = self.shared.try_lock() {
            if state.revision != self.last_revision {
                self.last_revision = state.revision;
                self.snapshot.current = state.current.clone();
                self.snapshot.history.clone_from(&state.history);
            }
        }
    }

    fn draw_window(&mut self, ui: &mut egui::Ui, ctx: &egui::Context) {
        let rect = ui.max_rect();
        let painter = ui.painter().clone();
        self.draw_background(rect, &painter);

        self.draw_header(ui, ctx, rect, &painter);
        self.draw_tabs(ui, rect, &painter);
        self.draw_details(rect, &painter);
        if self.settings_open {
            self.draw_settings(ctx, rect);
        }
    }

    fn draw_background(&self, rect: Rect, painter: &Painter) {
        let alpha = self.appearance.background[3];
        if let Some(texture) = &self.background_texture {
            // Dokulu yuvarlak RectShape hem kırpmayı hem kenar yumuşatmayı yapar.
            // Siyah karartma, aynı alfa korunarak doku rengine çarpılır.
            let brightness = ((1.0 - self.appearance.dimming) * 255.0).round() as u8;
            let tint = Color32::from_rgba_unmultiplied(brightness, brightness, brightness, alpha);
            let uv = Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0));
            painter.add(Shape::Rect(
                egui::epaint::RectShape::filled(rect, CornerRadius::same(14), tint)
                    .with_texture(texture.id(), uv),
            ));
        } else {
            painter.rect_filled(rect, CornerRadius::same(14), rgba(self.appearance.background));
        }
    }

    fn poll_image(&mut self, ctx: &egui::Context) {
        let Some(job) = &self.image_job else { return; };
        let result = match job.try_recv() {
            Ok(result) => result,
            Err(TryRecvError::Empty) => return,
            Err(TryRecvError::Disconnected) => ImageResult::Failed("Resim yükleme işlemi tamamlanamadı.".into()),
        };
        self.image_job = None;
        match result {
            ImageResult::Loaded(path, image) => {
                self.background_texture = Some(ctx.load_texture(
                    "custom_background", image, egui::TextureOptions::LINEAR,
                ));
                self.appearance.image_path = Some(path);
                self.notice = None;
            }
            ImageResult::Cancelled => {}
            ImageResult::Failed(message) => self.notice = Some(message),
        }
    }

    fn save_appearance(&mut self) {
        if self.appearance == self.saved_appearance && self.config_path.exists() { return; }
        match self.appearance.save(&self.config_path) {
            Ok(()) => self.saved_appearance = self.appearance.clone(),
            Err(_) => self.notice = Some("Ayarlar kaydedilemedi.".into()),
        }
    }

    fn draw_settings(&mut self, ctx: &egui::Context, rect: Rect) {
        if ctx.input(|i| i.key_pressed(egui::Key::Escape)) {
            self.settings_open = false;
            self.save_appearance();
            return;
        }

        let mut close = false;
        // Üstteki başlık ve üç kontrol erişilebilir kalır. Ana içerik değişmez.
        let origin = rect.min + Vec2::new(8.0, 49.0);
        egui::Area::new(egui::Id::unique("appearance_settings"))
            .order(egui::Order::Middle)
            .fixed_pos(origin)
            .movable(false)
            .fade_in(false)
            .show(ctx, |ui| {
                let frame = egui::Frame::new()
                    .fill(Color32::from_rgba_unmultiplied(26, 26, 29, 234))
                    .stroke(Stroke::new(1.0, Color32::from_gray(68)))
                    .corner_radius(10.0)
                    .inner_margin(10.0);
                frame.show(ui, |ui| {
                    ui.set_width(300.0);
                    ui.set_height(202.0);
                    ui.spacing_mut().item_spacing = Vec2::new(6.0, 5.0);
                    ui.horizontal(|ui| {
                        ui.selectable_value(&mut self.settings_tab, 0, "Renkler ve yazı");
                        ui.selectable_value(&mut self.settings_tab, 1, "Arka plan resmi");
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if ui.button("Kapat").clicked() { close = true; }
                        });
                    });
                    ui.separator();

                    if self.settings_tab == 0 {
                        egui::Grid::new("appearance_colors")
                            .num_columns(4)
                            .spacing(Vec2::new(7.0, 5.0))
                            .show(ui, |ui| {
                                ui.label("Arka plan");
                                color_control(ui, &mut self.appearance.background);
                                ui.label("Ana yazı");
                                color_control(ui, &mut self.appearance.primary);
                                ui.end_row();
                                ui.label("Grafik");
                                color_control(ui, &mut self.appearance.accent);
                                ui.label("Alt yazı");
                                color_control(ui, &mut self.appearance.secondary);
                                ui.end_row();
                            });
                        let mut opacity = (self.appearance.background[3] as f32 / 255.0 * 100.0).round();
                        ui.horizontal(|ui| {
                            ui.label("Opaklık");
                            if ui.add(egui::Slider::new(&mut opacity, 0.0..=100.0)
                                .suffix("%").integer()).changed() {
                                self.appearance.background[3] = (opacity * 255.0 / 100.0).round() as u8;
                            }
                        });
                        let mut scale = (self.appearance.font_scale * 100.0).round();
                        ui.horizontal(|ui| {
                            ui.label("Yazı boyutu");
                            if ui.add(egui::Slider::new(&mut scale, 85.0..=115.0)
                                .suffix("%").integer()).changed() {
                                self.appearance.font_scale = scale / 100.0;
                            }
                        });
                    } else {
                        ui.horizontal(|ui| {
                            if ui.add_enabled(self.image_job.is_none(), egui::Button::new("Resim Seç")).clicked() {
                                self.notice = None;
                                self.image_job = Some(background_job(ctx.clone(), None));
                            }
                            if ui.add_enabled(self.image_job.is_none() && self.appearance.image_path.is_some(),
                                egui::Button::new("Resmi Kaldır")).clicked() {
                                self.appearance.image_path = None;
                                self.background_texture = None;
                                self.notice = None;
                            }
                        });
                        if self.image_job.is_some() {
                            ui.label("Resim bekleniyor...");
                        } else if let Some(path) = &self.appearance.image_path {
                            let name = path.file_name().unwrap_or_default().to_string_lossy();
                            ui.add(egui::Label::new(name.as_ref()).truncate())
                                .on_hover_text(path.display().to_string());
                        } else {
                            ui.label("Resim seçilmedi");
                        }
                        let mut dim = (self.appearance.dimming * 100.0).round();
                        ui.horizontal(|ui| {
                            ui.label("Karartma");
                            if ui.add(egui::Slider::new(&mut dim, 0.0..=100.0)
                                .suffix("%").integer()).changed() {
                                self.appearance.dimming = dim / 100.0;
                            }
                        });
                        // Resim sekmesinde küçük bir önizleme; ana pencere boyutu sabit.
                        if let Some(texture) = &self.background_texture {
                            let (preview, _) = ui.allocate_exact_size(Vec2::new(56.0, 46.0), Sense::hover());
                            let brightness = ((1.0 - self.appearance.dimming) * 255.0).round() as u8;
                            let tint = Color32::from_rgba_unmultiplied(brightness, brightness, brightness, self.appearance.background[3]);
                            ui.painter().add(Shape::Rect(
                                egui::epaint::RectShape::filled(preview, 5.0, tint)
                                    .with_texture(texture.id(), Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0))),
                            ));
                        }
                    }
                    ui.separator();
                    ui.horizontal(|ui| {
                        if ui.add_enabled(self.image_job.is_none(), egui::Button::new("Varsayılanlar")).clicked() {
                            let osd = self.appearance.osd.clone();
                            self.appearance = Appearance::default();
                            self.appearance.osd = osd;
                            self.background_texture = None;
                            self.notice = None;
                        }
                        if let Some(message) = &self.notice {
                            ui.add(egui::Label::new(message).truncate()).on_hover_text(message);
                        } else {
                            ui.weak("Otomatik kaydedilir");
                        }
                    });
                });
            });
        if close {
            self.settings_open = false;
            self.save_appearance();
        }
    }

    fn fit_text(&self, painter: &Painter, pos: Pos2, align: Align2, text: impl ToString,
        base_size: f32, max_width: f32, max_height: f32, color: Color32) {
        let text = text.to_string();
        let mut size = base_size * self.appearance.font_scale;
        let layout = painter.layout_no_wrap(text.clone(), FontId::proportional(size), color);
        let bounds = layout.size();
        let factor = (max_width / bounds.x.max(1.0)).min(max_height / bounds.y.max(1.0)).min(1.0);
        size *= factor;
        painter.text(pos, align, text, FontId::proportional(size), color);
    }

    fn draw_header(&mut self, ui: &mut egui::Ui, ctx: &egui::Context, rect: Rect, painter: &Painter) {
        let origin = rect.min;
        let header = Rect::from_min_max(origin, Pos2::new(origin.x + 197.0, origin.y + 45.0));
        if ui.interact(header, ui.scope_id().with("window_drag"), Sense::click_and_drag()).drag_started() {
            ctx.send_viewport_cmd(ViewportCommand::StartDrag);
        }

        let monitor = Pos2::new(origin.x + 20.0, origin.y + 22.0);
        painter.rect_stroke(
            Rect::from_center_size(monitor, Vec2::new(17.0, 13.0)),
            2.0,
            Stroke::new(1.35, self.appearance.accent_color()),
            StrokeKind::Middle,
        );
        painter.line_segment(
            [Pos2::new(monitor.x - 6.0, monitor.y + 1.0), Pos2::new(monitor.x - 2.0, monitor.y + 1.0)],
            Stroke::new(1.1, self.appearance.accent_color()),
        );
        painter.line(
            vec![
                Pos2::new(monitor.x - 2.0, monitor.y + 1.0),
                Pos2::new(monitor.x, monitor.y - 3.0),
                Pos2::new(monitor.x + 2.0, monitor.y + 3.0),
                Pos2::new(monitor.x + 4.0, monitor.y),
                Pos2::new(monitor.x + 7.0, monitor.y),
            ],
            Stroke::new(1.2, self.appearance.accent_color()),
        );
        self.fit_text(painter,
            Pos2::new(origin.x + 36.0, origin.y + 22.0),
            Align2::LEFT_CENTER,
            "Performans",
            16.0, 156.0, 30.0,
            self.appearance.main_color(),
        );

        let gamepad = Pos2::new(origin.x + WIDTH - 126.0, origin.y + 22.0);
        let active_color = if self.appearance.osd.enabled { Color32::from_rgb(73, 225, 146) } else { self.appearance.muted_color() };
        if icon_button(ui, painter, gamepad, "game_osd", self.appearance.osd.enabled || self.osd_panel_open, "Oyun içi OSD / FPS", active_color) {
            self.osd_panel_open = !self.osd_panel_open;
            if !self.osd_panel_open { self.save_appearance(); }
        }
        draw_gamepad_icon(painter, gamepad, active_color);

        let opacity_button = Pos2::new(origin.x + WIDTH - 92.0, origin.y + 22.0);
        if icon_button(ui, painter, opacity_button, "appearance", self.settings_open, "Görünüm ayarları", self.appearance.accent_color()) {
            self.settings_open = !self.settings_open;
            if !self.settings_open { self.save_appearance(); }
        }
        draw_settings_icon(painter, opacity_button, if self.settings_open { self.appearance.accent_color() } else { self.appearance.muted_color() });

        let pin_button = Pos2::new(origin.x + WIDTH - 58.0, origin.y + 22.0);
        if icon_button(ui, painter, pin_button, "pin", self.pinned, "Her zaman üstte", self.appearance.accent_color()) {
            self.pinned = !self.pinned;
            ctx.send_viewport_cmd(ViewportCommand::WindowLevel(if self.pinned {
                WindowLevel::AlwaysOnTop
            } else {
                WindowLevel::Normal
            }));
        }
        draw_pin_icon(painter, pin_button, if self.pinned { self.appearance.accent_color() } else { self.appearance.muted_color() });

        let close_button = Pos2::new(origin.x + WIDTH - 24.0, origin.y + 22.0);
        if icon_button(ui, painter, close_button, "close", false, "Sistem tepsisine gizle", self.appearance.accent_color()) {
            if self.can_hide() { self.hide_to_tray(ctx); }
            else { self.notice = Some("Windows tepsisi kullanılamıyor.".into()); self.settings_open = true; }
        }
        draw_close_icon(painter, close_button, self.appearance.muted_color());

        painter.line_segment(
            [Pos2::new(origin.x + 14.0, origin.y + 45.0), Pos2::new(rect.max.x - 14.0, origin.y + 45.0)],
            Stroke::new(0.7, Color32::from_gray(57)),
        );
    }

    fn draw_tabs(&mut self, ui: &mut egui::Ui, rect: Rect, painter: &Painter) {
        let x = rect.min.x + 14.0;
        let top = rect.min.y + 53.0;
        let tab_width = 127.0;

        for (index, metric) in Metric::ALL.into_iter().enumerate() {
            let y = top + index as f32 * 40.2;
            let tab = Rect::from_min_size(Pos2::new(x, y), Vec2::new(tab_width, 35.0));
            let response = ui.interact(tab, ui.scope_id().with(("metric", index)), Sense::click());
            if !self.settings_open && response.clicked() {
                self.selected = metric;
            }
            if self.selected == metric {
                painter.rect_filled(tab, 6.0, Color32::from_rgb(53, 53, 53));
                painter.rect_filled(
                    Rect::from_min_size(Pos2::new(x + 1.0, y + 8.0), Vec2::new(2.0, 19.0)),
                    1.0,
                    self.appearance.accent_color(),
                );
            } else if !self.settings_open && response.hovered() {
                painter.rect_filled(tab, 6.0, Color32::from_rgba_unmultiplied(65, 65, 65, 130));
            }

            self.fit_text(painter,
                Pos2::new(x + 12.0, y + 17.0),
                Align2::LEFT_CENTER,
                metric.title(),
                14.0, 63.0, 30.0,
                self.appearance.main_color(),
            );
            let value = if !self.snapshot.current.available(metric) {
                "--".to_owned()
            } else if metric == Metric::Fps {
                self.snapshot.current.fps.map_or_else(|| "--".to_owned(), |v| format!("{v:.0}"))
            } else {
                format!("{}%", self.snapshot.current.value(metric).round() as i32)
            };
            self.fit_text(painter,
                Pos2::new(x + tab_width - 10.0, y + 17.0),
                Align2::RIGHT_CENTER,
                value,
                14.0, 45.0, 30.0,
                if self.selected == metric { self.appearance.main_color() } else { self.appearance.muted_color() },
            );
        }

        let divider_x = rect.min.x + 152.0;
        painter.line_segment(
            [Pos2::new(divider_x, top), Pos2::new(divider_x, rect.max.y - 13.0)],
            Stroke::new(0.8, Color32::from_gray(63)),
        );
    }

    fn draw_details(&self, rect: Rect, painter: &Painter) {
        let x = rect.min.x + 165.0;
        let right = rect.max.x - 14.0;
        let top = rect.min.y + 54.0;
        let value = if !self.snapshot.current.available(self.selected) {
            "--".to_owned()
        } else if self.selected == Metric::Fps {
            self.snapshot.current.fps.map_or_else(|| "--".to_owned(), |v| format!("{v:.0}"))
        } else {
            format!("%{}", self.snapshot.current.value(self.selected).round() as i32)
        };
        self.fit_text(painter,
            Pos2::new(x, top),
            Align2::LEFT_TOP,
            value,
            43.0, 161.0, 54.0,
            self.appearance.main_color(),
        );
        self.fit_text(painter,
            Pos2::new(x + 1.0, top + 54.0),
            Align2::LEFT_TOP,
            self.snapshot.current.secondary(self.selected),
            11.0, 160.0, 21.0,
            self.appearance.muted_color(),
        );

        let chart = Rect::from_min_max(
            Pos2::new(x, rect.min.y + 142.0),
            Pos2::new(right, rect.min.y + 238.0),
        );
        let y_top = chart.top() + 4.0;
        let y_bottom = chart.bottom() - 5.0;
        painter.line_segment(
            [Pos2::new(chart.left(), y_top), Pos2::new(chart.right(), y_top)],
            Stroke::new(0.7, Color32::from_gray(57)),
        );
        painter.line_segment(
            [Pos2::new(chart.left(), y_bottom), Pos2::new(chart.right(), y_bottom)],
            Stroke::new(0.7, Color32::from_gray(57)),
        );

        let history = &self.snapshot.history[self.selected.index()];
        let chart_max = if self.selected == Metric::Fps {
            (history.iter().copied().fold(100.0, f32::max) / 50.0).ceil() * 50.0
        } else { 100.0 };
        let mut line = Vec::with_capacity(POINTS);
        // Boş verileri sağa kaydırarak ilk örneklerin en sağdan birikmesini sağla.
        let left_padding = POINTS.saturating_sub(history.len());
        for (idx, value) in history.iter().enumerate() {
            let i = idx + left_padding;
            let px = chart.left() + (i as f32 / (POINTS - 1) as f32) * chart.width();
            let py = egui::lerp(y_bottom..=y_top, (value / chart_max).clamp(0.0, 1.0));
            line.push(Pos2::new(px, py));
        }

        if line.len() > 1 {
            let mut mesh = Mesh::default();
            for pair in line.windows(2) {
                let a = pair[0];
                let b = pair[1];
                let i = mesh.vertices.len() as u32;
                mesh.colored_vertex(a, self.appearance.accent_color().gamma_multiply(90.0 / 255.0));
                mesh.colored_vertex(b, self.appearance.accent_color().gamma_multiply(90.0 / 255.0));
                mesh.colored_vertex(Pos2::new(a.x, y_bottom), self.appearance.accent_color().gamma_multiply(5.0 / 255.0));
                mesh.colored_vertex(Pos2::new(b.x, y_bottom), self.appearance.accent_color().gamma_multiply(5.0 / 255.0));
                mesh.add_triangle(i, i + 1, i + 2);
                mesh.add_triangle(i + 1, i + 3, i + 2);
            }
            painter.add(Shape::mesh(mesh));
            painter.add(Shape::line(line, Stroke::new(1.8, self.appearance.accent_color())));
        }

        self.fit_text(painter,
            Pos2::new(chart.right(), y_top - 8.0),
            Align2::RIGHT_BOTTOM,
            format!("{chart_max:.0}"),
            10.0, 30.0, 15.0,
            self.appearance.muted_color(),
        );
        self.fit_text(painter,
            Pos2::new(chart.right(), y_bottom + 2.0),
            Align2::RIGHT_TOP,
            "0",
            10.0, 30.0, 16.0,
            self.appearance.muted_color(),
        );
        self.fit_text(painter,
            Pos2::new(x, rect.max.y - 16.0),
            Align2::LEFT_CENTER,
            "60 Saniye",
            11.0, 105.0, 19.0,
            self.appearance.muted_color(),
        );
    }
}

impl eframe::App for PerformanceApp {
    fn logic(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        #[cfg(windows)]
        while let Some(action) = self.tray.as_ref().and_then(tray::Tray::next) {
            match action {
                tray::Action::Open => {
                    if self.exiting { break; }
                    self.hidden = false;
                    ctx.send_viewport_cmd(ViewportCommand::Visible(true));
                    ctx.send_viewport_cmd(ViewportCommand::Minimized(false));
                    ctx.send_viewport_cmd(ViewportCommand::Focus);
                    ctx.request_repaint();
                }
                tray::Action::Exit => {
                    self.exiting = true;
                    self.save_appearance();
                    ctx.send_viewport_cmd(ViewportCommand::Close);
                    ctx.request_repaint();
                    break;
                }
            }
        }
        if !self.exiting && ctx.input(|i| i.viewport().close_requested()) {
            ctx.send_viewport_cmd(ViewportCommand::CancelClose);
            if self.can_hide() { self.hide_to_tray(ctx); }
            else { self.notice = Some("Windows tepsisi kullanılamıyor.".into()); self.settings_open = true; }
        }
        if self.hidden && self.appearance.osd.enabled && !self.exiting {
            ctx.send_viewport_cmd(ViewportCommand::RequestPaintWhileHidden);
        }
    }

    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        self.sync_latest();
        let ctx = ui.ctx().clone();
        self.poll_image(&ctx);
        if !self.hidden && !self.exiting {
            self.draw_window(ui, &ctx);
        }
        if self.osd_panel_open && !self.hidden && !self.exiting {
            let before = self.appearance.osd.clone();
            self.osd_panel_open = osd::controls(&ctx, &mut self.appearance.osd, &self.snapshot.current);
            if self.appearance.osd != before {
                self.osd_enabled.store(self.appearance.osd.enabled, Ordering::Relaxed);
                self.fps_enabled.store(self.appearance.osd.enabled && self.appearance.osd.fps, Ordering::Relaxed);
                self.save_appearance();
                ctx.request_repaint_of(egui::ViewportId::ROOT);
            }
        }
        if !self.exiting { osd::show(&ctx, &self.appearance.osd, &self.snapshot.current); }
    }

    fn clear_color(&self, _visuals: &egui::Visuals) -> [f32; 4] {
        [0.0, 0.0, 0.0, 0.0]
    }
}

impl Drop for PerformanceApp {
    fn drop(&mut self) {
        self.live.store(false, Ordering::Relaxed);
        if let Some(sampler) = self.sampler_thread.take() {
            // Release the application's own ETW session on normal shutdown.
            sampler.thread().unpark();
            let _ = sampler.join();
        }
        self.save_appearance();
    }
}

fn install_windows_font(ctx: &egui::Context) {
    if let Ok(bytes) = std::fs::read(r"C:\Windows\Fonts\segoeui.ttf") {
        let mut definitions = FontDefinitions::default();
        definitions.font_data.insert("segoeui".to_owned(), Arc::new(FontData::from_owned(bytes)));
        if let Some(family) = definitions.families.get_mut(&FontFamily::Proportional) {
            family.insert(0, "segoeui".to_owned());
        }
        ctx.set_fonts(definitions);
    }
}

fn icon_button(
    ui: &mut egui::Ui,
    painter: &Painter,
    center: Pos2,
    id: &'static str,
    active: bool,
    tooltip: &str,
    accent: Color32,
) -> bool {
    let rect = Rect::from_center_size(center, Vec2::splat(29.0));
    let response = ui.interact(rect, ui.scope_id().with(id), Sense::click());
    if response.hovered() || active {
        painter.rect_filled(
            rect,
            6.0,
            if active {
                accent.gamma_multiply(45.0 / 255.0)
            } else {
                Color32::from_gray(52)
            },
        );
    }
    let clicked = response.clicked();
    response.on_hover_text(tooltip);
    clicked
}

fn color_control(ui: &mut egui::Ui, value: &mut [u8; 4]) {
    let response = ui.add(egui::Button::new(" ")
        .fill(rgba(*value))
        .min_size(Vec2::new(31.0, 16.0)));
    // color_edit_button_srgba'nın varsayılan 275×275 renk alanı bu
    // pencereye sığmaz. Aynı egui renk seçicisini kompakt bir popup'ta aç.
    egui::Popup::menu(&response)
        .close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside)
        .show(|ui| {
            ui.spacing_mut().slider_width = 104.0;
            ui.spacing_mut().interact_size.y = 17.0;
            ui.spacing_mut().item_spacing.y = 3.0;
            let mut hsv = egui::ecolor::Hsva::from_srgb([value[0], value[1], value[2]]);
            hsv.a = f32::from(value[3]) / 255.0;
            let hue_id = response.id.with("last_hue");
            if hsv.s == 0.0 {
                hsv.h = ui.ctx().data_mut(|d| d.get_temp::<f32>(hue_id)).unwrap_or(hsv.h);
            }
            if egui::color_picker::color_picker_hsva_2d(
                ui, &mut hsv, egui::color_picker::Alpha::OnlyBlend,
            ) {
                *value = hsv.to_srgba_unmultiplied();
                ui.ctx().data_mut(|d| d.insert_temp(hue_id, hsv.h));
            }
        });
}

fn draw_settings_icon(painter: &Painter, center: Pos2, color: Color32) {
    let stroke = Stroke::new(1.4, color);
    for (y, knob) in [(-5.0, -2.0), (0.0, 3.0), (5.0, -3.0)] {
        painter.line_segment([center + Vec2::new(-7.0, y), center + Vec2::new(7.0, y)], stroke);
        painter.circle_filled(center + Vec2::new(knob, y), 2.2, color);
    }
}

fn draw_gamepad_icon(painter: &Painter, center: Pos2, color: Color32) {
    let stroke = Stroke::new(1.5, color);
    painter.add(Shape::closed_line(
        [(-8.0,-5.0),(8.0,-5.0),(11.0,3.0),(9.0,6.0),(4.0,3.0),(-4.0,3.0),(-9.0,6.0),(-11.0,3.0)]
            .into_iter().map(|(x,y)| center + Vec2::new(x,y)).collect(),
        stroke,
    ));
    painter.line_segment([center + Vec2::new(-7.0,-1.0), center + Vec2::new(-3.0,-1.0)], stroke);
    painter.line_segment([center + Vec2::new(-5.0,-3.0), center + Vec2::new(-5.0,1.0)], stroke);
    painter.circle_filled(center + Vec2::new(4.0,-1.0), 1.2, color);
    painter.circle_filled(center + Vec2::new(7.0,1.0), 1.2, color);
}

fn draw_pin_icon(painter: &Painter, center: Pos2, color: Color32) {
    let stroke = Stroke::new(1.6, color);
    painter.line_segment([center + Vec2::new(-5.0, -5.0), center + Vec2::new(5.0, -5.0)], stroke);
    painter.line_segment([center + Vec2::new(-3.0, -5.0), center + Vec2::new(-3.0, 1.0)], stroke);
    painter.line_segment([center + Vec2::new(3.0, -5.0), center + Vec2::new(3.0, 1.0)], stroke);
    painter.line_segment([center + Vec2::new(-5.0, 1.0), center + Vec2::new(5.0, 1.0)], stroke);
    painter.line_segment([center + Vec2::new(0.0, 1.0), center + Vec2::new(0.0, 8.0)], stroke);
}

fn draw_close_icon(painter: &Painter, center: Pos2, color: Color32) {
    painter.line_segment(
        [center + Vec2::new(-5.0, -5.0), center + Vec2::new(5.0, 5.0)],
        Stroke::new(1.6, color),
    );
    painter.line_segment(
        [center + Vec2::new(5.0, -5.0), center + Vec2::new(-5.0, 5.0)],
        Stroke::new(1.6, color),
    );
}

#[cfg(target_os = "windows")]
mod pdh {
    use std::{collections::HashMap, ptr};
    use windows::{core::Interface, Win32::{Foundation::LUID, Graphics::Dxgi::*}};

    // Windows SDK d3dkmthk.h ABI, x64. Read-only adapter queries.
    #[repr(C)]
    struct OpenAdapter { luid: LUID, handle: u32 }
    #[repr(C)]
    struct QueryAdapter { handle: u32, kind: u32, data: *mut std::ffi::c_void, size: u32 }
    #[repr(C)]
    struct CloseAdapter { handle: u32 }
    #[repr(C)]
    #[derive(Default)]
    struct AdapterPerf {
        physical: u32, memory_frequency: u64, max_memory_frequency: u64,
        max_memory_frequency_oc: u64, memory_bandwidth: u64, pcie_bandwidth: u64,
        fan: u32, power: u32, temperature: u32, power_override: u8,
    }
    #[repr(C)]
    #[derive(Default)]
    struct NodePerf {
        node: u32, physical: u32, frequency: u64, max_frequency: u64,
        max_frequency_oc: u64, voltage: u32, voltage_max: u32, voltage_max_oc: u32,
        transition_latency: u64,
    }
    #[link(name = "gdi32")]
    unsafe extern "system" {
        fn D3DKMTOpenAdapterFromLuid(data: *mut OpenAdapter) -> i32;
        fn D3DKMTQueryAdapterInfo(data: *const QueryAdapter) -> i32;
        fn D3DKMTCloseAdapter(data: *const CloseAdapter) -> i32;
    }
    pub struct Adapter {
        pub name: String, pub vendor: u32, pub total: u64, pub key: String,
        dxgi: Option<IDXGIAdapter3>, handle: u32,
    }
    impl Adapter {
        pub fn select() -> Option<Self> {
            unsafe {
                let factory: IDXGIFactory1 = CreateDXGIFactory1().ok()?;
                let mut candidates = Vec::new();
                for index in 0..64 {
                    let Ok(adapter) = factory.EnumAdapters1(index) else { break };
                    let Ok(desc) = adapter.GetDesc1() else { continue };
                    if desc.Flags & DXGI_ADAPTER_FLAG_SOFTWARE.0 as u32 != 0 { continue; }
                    candidates.push((desc, adapter));
                }
                // Prefer the adapter with the largest dedicated video memory.
                let (desc, adapter) = candidates.into_iter().max_by_key(|(d, _)| d.DedicatedVideoMemory)?;
                let end = desc.Description.iter().position(|&c| c == 0).unwrap_or(desc.Description.len());
                let mut opened = OpenAdapter { luid: desc.AdapterLuid, handle: 0 };
                if D3DKMTOpenAdapterFromLuid(&mut opened) != 0 { opened.handle = 0; }
                Some(Self {
                    name: String::from_utf16_lossy(&desc.Description[..end]),
                    vendor: desc.VendorId,
                    total: desc.DedicatedVideoMemory as u64,
                    key: format!("luid_0x{:08x}_0x{:08x}_phys_0", desc.AdapterLuid.HighPart as u32, desc.AdapterLuid.LowPart),
                    dxgi: adapter.cast().ok(),
                    handle: opened.handle,
                })
            }
        }
        pub fn local_usage(&self) -> Option<u64> {
            let mut info = DXGI_QUERY_VIDEO_MEMORY_INFO::default();
            unsafe { self.dxgi.as_ref()?.QueryVideoMemoryInfo(0, DXGI_MEMORY_SEGMENT_GROUP_LOCAL, &mut info).ok()?; }
            Some(info.CurrentUsage)
        }
        fn query<T>(&self, kind: u32, value: &mut T) -> bool {
            if self.handle == 0 { return false; }
            let query = QueryAdapter { handle: self.handle, kind, data: (value as *mut T).cast(), size: std::mem::size_of::<T>() as u32 };
            unsafe { D3DKMTQueryAdapterInfo(&query) == 0 }
        }
        pub fn sensors(&self, node: Option<u32>) -> (Option<u32>, Option<u32>) {
            let mut perf = AdapterPerf::default();
            let temp = if self.query(62, &mut perf) && (1..=1500).contains(&perf.temperature) {
                Some((perf.temperature + 5) / 10)
            } else { None };
            let clock = node.and_then(|node| {
                let mut perf = NodePerf { node, ..Default::default() };
                if self.query(61, &mut perf) && (1_000_000..=10_000_000_000).contains(&perf.frequency) {
                    Some((perf.frequency / 1_000_000) as u32)
                } else { None }
            });
            (temp, clock)
        }
    }
    impl Drop for Adapter {
        fn drop(&mut self) {
            if self.handle != 0 { unsafe { D3DKMTCloseAdapter(&CloseAdapter { handle: self.handle }); } }
        }
    }

    type Handle = isize;
    const PDH_FMT_DOUBLE: u32 = 0x0000_0200;
    const PDH_MORE_DATA: u32 = 0x8000_07D2;

    #[repr(C)]
    struct CounterValue {
        status: u32,
        // Bu alan C birleşiminin double karşılığıdır (8 bayt hizalı).
        value: f64,
    }

    #[repr(C)]
    struct CounterItem {
        name: *const u16,
        value: CounterValue,
    }

    #[link(name = "pdh")]
    unsafe extern "system" {
        fn PdhOpenQueryW(data_source: *const u16, user_data: usize, query: *mut Handle) -> u32;
        fn PdhAddEnglishCounterW(query: Handle, path: *const u16, user_data: usize, counter: *mut Handle) -> u32;
        fn PdhCollectQueryData(query: Handle) -> u32;
        fn PdhGetFormattedCounterArrayW(
            counter: Handle,
            format: u32,
            bytes: *mut u32,
            items: *mut u32,
            buffer: *mut CounterItem,
        ) -> u32;
        fn PdhCloseQuery(query: Handle) -> u32;
    }

    #[derive(Default)]
    pub struct GpuValues {
        pub utilization: Option<f32>,
        pub memory_used: Option<u64>,
        pub node: Option<u32>,
    }

    pub struct PdhSampler {
        query: Handle,
        engine: Handle,
        memory_used: Handle,
    }

    impl PdhSampler {
        pub fn new() -> Option<Self> {
            let mut query = 0;
            // SAFETY: Windows PDH API, geçerli çıktı işaretçisi ve sıfır null kaynak.
            if unsafe { PdhOpenQueryW(ptr::null(), 0, &mut query) } != 0 {
                return None;
            }

            let mut this = Self { query, engine: 0, memory_used: 0 };
            this.engine = this.add_counter(r"\GPU Engine(*)\Utilization Percentage");
            this.memory_used = this.add_counter(r"\GPU Adapter Memory(*)\Dedicated Usage");
            if this.engine == 0 && this.memory_used == 0 {
                return None;
            }
            // İlk ölçüm hız sayaçları için referans zamanıdır.
            unsafe { PdhCollectQueryData(this.query) };
            Some(this)
        }

        fn add_counter(&self, path: &str) -> Handle {
            let wide: Vec<u16> = path.encode_utf16().chain(Some(0)).collect();
            let mut counter = 0;
            // SAFETY: Geçerli, null ile sonlanan UTF-16 yol ve PDH sorgu tanıtıcısı.
            if unsafe { PdhAddEnglishCounterW(self.query, wide.as_ptr(), 0, &mut counter) } == 0 {
                counter
            } else {
                0
            }
        }

        pub fn sample(&mut self, adapter_key: &str) -> GpuValues {
            if unsafe { PdhCollectQueryData(self.query) } != 0 {
                return GpuValues::default();
            }

            let mut results = GpuValues::default();
            // Aynı GPU motorunun farklı işlemlere ait örneklerini topla;
            // ekrandaki genel GPU yükü için en yoğun motoru kullan.
            let mut engines = HashMap::<String, f64>::new();
            for (name, value) in self.read_values(self.engine) {
                let lower = name.to_ascii_lowercase();
                if !lower.contains(adapter_key) { continue; }
                let key = lower.find("_luid_").map_or(lower.as_str(), |i| &lower[i..]);
                *engines.entry(key.to_owned()).or_default() += value.max(0.0);
            }
            if let Some((name, value)) = engines.iter().max_by(|a,b| a.1.total_cmp(b.1)) {
                results.utilization = Some(value.clamp(0.0, 100.0) as f32);
                results.node = name.split("_eng_").nth(1).and_then(|s| s.split('_').next()).and_then(|s| s.parse().ok());
            }
            results.memory_used = self.read_values(self.memory_used)
                .into_iter().find(|(name, _)| name.eq_ignore_ascii_case(adapter_key))
                .map(|(_, value)| value.max(0.0) as u64);
            results
        }

        fn read_values(&self, counter: Handle) -> Vec<(String, f64)> {
            if counter == 0 {
                return Vec::new();
            }
            let (mut bytes, mut count) = (0u32, 0u32);
            // SAFETY: İlk çağrıda yalnızca gereken tampon boyutunu sorguluyoruz.
            let result = unsafe {
                PdhGetFormattedCounterArrayW(counter, PDH_FMT_DOUBLE, &mut bytes, &mut count, ptr::null_mut())
            };
            if result != PDH_MORE_DATA || bytes == 0 || bytes > 4 * 1024 * 1024 {
                return Vec::new();
            }

            // `u64` temelli tampon, 64-bit Windows işaretçileri ve double için
            // uygun hizalamayı sağlar. PDH, isim işaretçilerini bu tamponda tutar.
            let mut buffer = vec![0u64; (bytes as usize).div_ceil(8)];
            let ptr = buffer.as_mut_ptr().cast::<CounterItem>();
            let result = unsafe {
                PdhGetFormattedCounterArrayW(counter, PDH_FMT_DOUBLE, &mut bytes, &mut count, ptr)
            };
            if result != 0 {
                return Vec::new();
            }

            let mut output = Vec::with_capacity(count as usize);
            for index in 0..count as usize {
                // SAFETY: Başarılı PDH çağrısı `count` geçerli öğeyi tamponda doldurur.
                let item = unsafe { &*ptr.add(index) };
                if item.name.is_null() || item.value.status > 1 || !item.value.value.is_finite() {
                    continue;
                }
                // Windows tarafından dönen UTF-16 ismi en fazla 1024 kod birimi ile sınırla.
                let mut length = 0;
                unsafe {
                    while length < 1024 && *item.name.add(length) != 0 {
                        length += 1;
                    }
                }
                let name = unsafe { String::from_utf16_lossy(std::slice::from_raw_parts(item.name, length)) };
                output.push((name, item.value.value));
            }
            output
        }
    }

    impl Drop for PdhSampler {
        fn drop(&mut self) {
            if self.query != 0 {
                // SAFETY: Yalnızca bu örnek tarafından açılmış sorgu kapatılır.
                unsafe { PdhCloseQuery(self.query) };
            }
        }
    }
}

fn run() -> eframe::Result {
    let mut config = eframe::egui_wgpu::WgpuConfiguration::default();
    if let eframe::egui_wgpu::WgpuSetup::CreateNew(setup) = &mut config.wgpu_setup {
        setup.instance_descriptor.backends = wgpu::Backends::DX12;
    }
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("Performans")
            .with_icon(app_icon())
            .with_inner_size([WIDTH, HEIGHT])
            .with_resizable(false)
            .with_decorations(false)
            .with_has_shadow(false)
            .with_transparent(true),
        renderer: eframe::Renderer::Wgpu,
        wgpu_options: config,
        ..eframe::NativeOptions::default()
    };

    eframe::run_native(
        "Performans",
        options,
        Box::new(|cc| Ok(Box::new(PerformanceApp::new(cc)))),
    )
}

fn main() -> std::process::ExitCode {
    if let Err(error) = run() {
        #[cfg(windows)]
        {
            use windows::{core::{w, PCWSTR}, Win32::{Foundation::HWND, UI::WindowsAndMessaging::{MessageBoxW, MB_ICONERROR}}};
            let message: Vec<u16> = format!("Performans başlatılamadı.\n{error}").encode_utf16().chain([0]).collect();
            unsafe { MessageBoxW(Some(HWND::default()), PCWSTR(message.as_ptr()), w!("Performans"), MB_ICONERROR) };
        }
        #[cfg(not(windows))]
        eprintln!("{error}");
        return std::process::ExitCode::FAILURE;
    }
    std::process::ExitCode::SUCCESS
}

#[cfg(test)]
mod tests {
    use super::*;

    struct TestDirectory(PathBuf);
    impl TestDirectory {
        fn new() -> Self {
            let path = std::env::temp_dir().join(format!(
                "performans-test-{}-{}", std::process::id(),
                std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()
            ));
            std::fs::create_dir_all(&path).unwrap();
            Self(path)
        }
    }
    impl Drop for TestDirectory {
        fn drop(&mut self) { let _ = std::fs::remove_dir_all(&self.0); }
    }

    #[test]
    fn config_round_trip_and_replacement() {
        let dir = TestDirectory::new();
        let path = dir.0.join("config.json");
        let mut appearance = Appearance {
            background: [9, 20, 30, 123],
            primary: [255, 130, 70, 255],
            secondary: [120, 180, 100, 255],
            accent: [99, 70, 170, 255],
            font_scale: 1.15,
            dimming: 0.35,
            image_path: Some(dir.0.join("Arka plan ş.png")),
            osd: osd::OsdSettings { enabled: true, corner: osd::Corner::BottomRight, font_size: 22.0, ..Default::default() },
        };
        appearance.save(&path).unwrap();
        assert_eq!(Appearance::load(&path), (appearance.clone(), None));
        appearance.font_scale = 0.85;
        appearance.image_path = None;
        appearance.save(&path).unwrap();
        assert_eq!(Appearance::load(&path), (appearance, None));
    }

    #[test]
    fn image_cover_crops_center_and_limits_texture_size() {
        let mut image = image::RgbaImage::from_pixel(400, 100, image::Rgba([255, 0, 0, 255]));
        for y in 0..100 {
            for x in 130..270 { image.put_pixel(x, y, image::Rgba([0, 255, 0, 255])); }
        }
        // Test the image transformation in memory; filesystem temp paths are
        // not reliable on every Windows CI runner.
        let texture = prepare_background(image::DynamicImage::ImageRgba8(image)).unwrap();
        assert_eq!(texture.size, [680, 560]);
        assert!(texture.pixels.iter().all(|p| *p == Color32::GREEN));
    }

    #[test]
    fn settings_fit_fixed_viewport_in_both_tabs() {
        let dir = TestDirectory::new();
        let ctx = egui::Context::default();
        ctx.set_visuals(egui::Visuals::dark());
        install_windows_font(&ctx);
        let mut app = PerformanceApp {
            shared: Arc::new(Mutex::new(SharedSamples::default())),
            live: Arc::new(AtomicBool::new(false)),
            sampler_thread: None,
            snapshot: SharedSamples::default(),
            last_revision: 0,
            selected: Metric::Cpu,
            pinned: false,
            appearance: Appearance::default(),
            saved_appearance: Appearance::default(),
            config_path: dir.0.join("config.json"),
            background_texture: None,
            image_job: None,
            settings_open: true,
            settings_tab: 0,
            notice: None,
            osd_panel_open: false,
            osd_enabled: Arc::new(AtomicBool::new(false)),
            fps_enabled: Arc::new(AtomicBool::new(false)),
            #[cfg(windows)]
            tray: None,
            hidden: false,
            exiting: false,
        };
        let viewport = Rect::from_min_size(Pos2::ZERO, Vec2::new(WIDTH, HEIGHT));
        for tab in [0, 1] {
            app.settings_tab = tab;
            if tab == 1 {
                app.appearance.image_path = Some(dir.0.join("Çok uzun arka plan resmi adı.png"));
                app.background_texture = Some(ctx.load_texture(
                    "test_image", egui::ColorImage::filled([2, 2], Color32::BLUE), egui::TextureOptions::LINEAR,
                ));
            }
            for _ in 0..3 {
                let mut output = ctx.run_ui(egui::RawInput {
                    screen_rect: Some(viewport), ..Default::default()
                }, |ui| app.draw_window(ui, &ctx));
                // Headless tests do not have a renderer to apply texture changes.
                output.textures_delta.clear();
            }
            let area = ctx.memory(|m| m.area_rect(egui::Id::unique("appearance_settings"))).unwrap();
            assert!(viewport.contains_rect(area), "tab {tab}, settings rect: {area:?}");
            assert!(area.top() >= 45.0, "tab {tab} overlaps title: {area:?}");
        }
    }
}

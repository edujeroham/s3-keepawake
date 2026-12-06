//! S3 Keep-Awake: ventana de estado + log + bandeja del sistema.
//! Lee el medidor de pico (Core Audio, IAudioMeterInformation) de la placa elegida. Cuando no
//! pasa sonido durante el tiempo configurado, el parlante ya entró en reposo, así que emite un
//! tono corto (frecuencia, duración y nivel configurables) por esa misma placa para despertarlo.
//! Con música hay señal y no se emite nada. Proyecto independiente, sin relación con
//! Bang & Olufsen. Inspirado en https://github.com/d-0-s-t/beoplay-s3-volume-control (MIT).
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{FromSample, SampleFormat, SizedSample, Stream, StreamConfig};
use std::collections::VecDeque;
use std::f32::consts::TAU;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

type Res<T> = Result<T, Box<dyn std::error::Error>>;

const FREQ: f32 = 1000.0; // frecuencia inicial del tono (1 kHz: el que despierta al S3)
const CLICK_MS: f32 = 150.0;

struct Shared {
    on: AtomicBool,
    amp: AtomicU32,        // amplitud del tono (bits f32)
    freq: AtomicU32,       // frecuencia del tono en Hz (bits f32)
    click_ms: AtomicU32,   // duración del tono en ms (bits f32)
    silence_ms: AtomicU64, // silencio que dispara el tono, en ms
    tone_left: AtomicU64,  // tono one-shot: muestras restantes
    tone_total: AtomicU64, // tono one-shot: muestras totales (para el fade)
    sr: AtomicU32,         // sample rate del device abierto
    peak: AtomicU32,       // último pico leído (bits f32)
    playing: AtomicBool,
    silent_ms: AtomicU64,
    clicks: AtomicU64,
    dev_gen: AtomicU64,
    default_ok: AtomicBool, // la salida por defecto de Windows es la placa elegida
}

/// Dispara un tono one-shot con los parámetros actuales (duración en muestras).
fn fire_tone(sh: &Shared) {
    let len = click_samples(sh);
    sh.tone_total.store(len, Ordering::Relaxed);
    sh.tone_left.store(len, Ordering::Relaxed);
}

/// Largo del click en muestras según la duración (ms) y el sample rate actuales.
fn click_samples(sh: &Shared) -> u64 {
    let ms = f32::from_bits(sh.click_ms.load(Ordering::Relaxed));
    let sr = sh.sr.load(Ordering::Relaxed) as f32;
    ((ms / 1000.0 * sr) as u64).max(1)
}

#[derive(Clone)]
struct Logger {
    buf: Arc<Mutex<VecDeque<String>>>,
    start: Instant,
}
impl Logger {
    fn new() -> Self {
        Self { buf: Arc::new(Mutex::new(VecDeque::new())), start: Instant::now() }
    }
    fn push(&self, msg: impl Into<String>) {
        let line = format!("[t+{:>6.1}s] {}", self.start.elapsed().as_secs_f32(), msg.into());
        let mut b = self.buf.lock().unwrap();
        if b.len() >= 500 {
            b.pop_front();
        }
        b.push_back(line);
    }
    fn lines(&self) -> Vec<String> {
        self.buf.lock().unwrap().iter().cloned().collect()
    }
}

fn build<T>(device: &cpal::Device, config: &StreamConfig, sh: Arc<Shared>) -> Res<Stream>
where
    T: SizedSample + FromSample<f32>,
{
    let sr = config.sample_rate.0 as f32;
    let ch = config.channels as usize;
    let fade = ((0.005 * sr) as u64).max(1); // 5 ms de fade in/out
    let mut phase = 0f32;
    let stream = device.build_output_stream(
        config,
        move |data: &mut [T], _| {
            let amp = f32::from_bits(sh.amp.load(Ordering::Relaxed));
            let freq = f32::from_bits(sh.freq.load(Ordering::Relaxed));
            let step = TAU * freq / sr;
            for frame in data.chunks_mut(ch) {
                let left = sh.tone_left.load(Ordering::Relaxed);
                let v = if left > 0 {
                    let total = sh.tone_total.load(Ordering::Relaxed);
                    let elapsed = total - left;
                    sh.tone_left.store(left - 1, Ordering::Relaxed);
                    let e = (elapsed.min(left) as f32 / fade as f32).min(1.0); // trapecio
                    let s = phase.sin() * amp * e;
                    phase += step;
                    if phase > TAU {
                        phase -= TAU;
                    }
                    s
                } else {
                    0.0
                };
                let s = T::from_sample(v);
                for x in frame {
                    *x = s;
                }
            }
        },
        |e| eprintln!("error de audio: {e}"),
        None,
    )?;
    Ok(stream)
}

/// Fila: etiqueta + [−] + slider + [+]. Devuelve true si cambió.
fn stepper(
    ui: &mut eframe::egui::Ui,
    label: &str,
    val: &mut f32,
    min: f32,
    max: f32,
    step: f32,
    suffix: &str,
) -> bool {
    use eframe::egui;
    let mut changed = false;
    ui.horizontal(|ui| {
        ui.label(label);
        if ui.small_button("−").clicked() {
            *val = (*val - step).max(min);
            changed = true;
        }
        if ui
            .add(egui::Slider::new(val, min..=max).suffix(suffix))
            .changed()
        {
            changed = true;
        }
        if ui.small_button("+").clicked() {
            *val = (*val + step).min(max);
            changed = true;
        }
    });
    changed
}

fn start_output(host: &cpal::Host, name: &str, sh: &Arc<Shared>, logger: &Logger) -> Res<Stream> {
    let device = host
        .output_devices()?
        .find(|d| d.name().map(|n| n == name).unwrap_or(false))
        .or_else(|| host.default_output_device())
        .ok_or("sin dispositivo de salida")?;
    let supported = device.default_output_config()?;
    let fmt = supported.sample_format();
    let config: StreamConfig = supported.into();
    let sr = config.sample_rate.0;
    sh.sr.store(sr, Ordering::Relaxed);
    let stream = match fmt {
        SampleFormat::F32 => build::<f32>(&device, &config, sh.clone())?,
        SampleFormat::I16 => build::<i16>(&device, &config, sh.clone())?,
        SampleFormat::U16 => build::<u16>(&device, &config, sh.clone())?,
        SampleFormat::I32 => build::<i32>(&device, &config, sh.clone())?,
        other => return Err(format!("formato no soportado: {other:?}").into()),
    };
    stream.play()?;
    logger.push(format!("Salida abierta: {name} ({sr} Hz, {fmt:?})"));
    Ok(stream)
}

fn spawn_monitor(sh: Arc<Shared>, target: Arc<Mutex<String>>, thresh: f32, logger: Logger) {
    std::thread::spawn(move || loop {
        if let Err(e) = monitor_loop(&sh, &target, thresh, &logger) {
            logger.push(format!("monitor error: {e:?} (reintento 2s)"));
            std::thread::sleep(Duration::from_secs(2));
        }
    });
}

fn monitor_loop(
    sh: &Arc<Shared>,
    target: &Arc<Mutex<String>>,
    thresh: f32,
    logger: &Logger,
) -> Res<()> {
    use windows::Win32::Devices::FunctionDiscovery::PKEY_Device_FriendlyName;
    use windows::Win32::Media::Audio::Endpoints::IAudioMeterInformation;
    use windows::Win32::Media::Audio::{
        eConsole, eRender, IMMDeviceEnumerator, MMDeviceEnumerator, DEVICE_STATE_ACTIVE,
    };
    use windows::Win32::System::Com::{
        CoCreateInstance, CoInitializeEx, CLSCTX_ALL, COINIT_MULTITHREADED, STGM_READ,
    };

    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        let enumerator: IMMDeviceEnumerator =
            CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?;

        let mut my_gen = u64::MAX;
        let mut meter: Option<IAudioMeterInformation> = None;
        let mut last_sound = Instant::now();
        let mut mute_until = Instant::now();

        loop {
            let g = sh.dev_gen.load(Ordering::Relaxed);
            if g != my_gen || meter.is_none() {
                my_gen = g;
                let want = target.lock().unwrap().clone();
                let mut matched_name = String::new();
                let device = if want.is_empty() {
                    enumerator.GetDefaultAudioEndpoint(eRender, eConsole).ok()
                } else {
                    let mut found = None;
                    if let Ok(col) = enumerator.EnumAudioEndpoints(eRender, DEVICE_STATE_ACTIVE) {
                        let n = col.GetCount().unwrap_or(0);
                        for i in 0..n {
                            if let Ok(d) = col.Item(i) {
                                if let Ok(store) = d.OpenPropertyStore(STGM_READ) {
                                    if let Ok(pv) = store.GetValue(&PKEY_Device_FriendlyName) {
                                        let name = pv.to_string();
                                        let a = name.to_lowercase();
                                        let b = want.to_lowercase();
                                        if a == b || a.contains(&b) || b.contains(&a) {
                                            matched_name = name;
                                            found = Some(d);
                                            break;
                                        }
                                    }
                                }
                            }
                        }
                    }
                    found.or_else(|| enumerator.GetDefaultAudioEndpoint(eRender, eConsole).ok())
                };
                meter = match device {
                    Some(d) => d.Activate::<IAudioMeterInformation>(CLSCTX_ALL, None).ok(),
                    None => None,
                };
                if meter.is_some() {
                    logger.push(format!(
                        "Monitor escuchando: {}",
                        if matched_name.is_empty() { "(salida por defecto)".into() } else { matched_name }
                    ));
                } else {
                    logger.push(format!("Monitor: no encontré la placa '{want}'"));
                }
                last_sound = Instant::now();
            }

            std::thread::sleep(Duration::from_millis(150));
            let now = Instant::now();
            let peak = meter
                .as_ref()
                .and_then(|m| m.GetPeakValue().ok())
                .unwrap_or(0.0);
            sh.peak.store(peak.to_bits(), Ordering::Relaxed);

            // ¿la salida por defecto de Windows es la placa elegida?
            let want = target.lock().unwrap().clone();
            let default_ok = if want.is_empty() {
                true
            } else {
                let dn = enumerator
                    .GetDefaultAudioEndpoint(eRender, eConsole)
                    .ok()
                    .and_then(|d| d.OpenPropertyStore(STGM_READ).ok())
                    .and_then(|s| s.GetValue(&PKEY_Device_FriendlyName).ok())
                    .map(|pv| pv.to_string())
                    .unwrap_or_default()
                    .to_lowercase();
                let b = want.to_lowercase();
                !dn.is_empty() && (dn == b || dn.contains(&b) || b.contains(&dn))
            };
            sh.default_ok.store(default_ok, Ordering::Relaxed);
            let heard = peak > thresh;
            if now >= mute_until && heard {
                last_sound = now;
            }
            let silent_for = now.saturating_duration_since(last_sound);
            sh.playing.store(heard, Ordering::Relaxed);
            sh.silent_ms.store(silent_for.as_millis() as u64, Ordering::Relaxed);

            let silence = Duration::from_millis(sh.silence_ms.load(Ordering::Relaxed));
            if sh.on.load(Ordering::Relaxed)
                && default_ok
                && meter.is_some()
                && silent_for >= silence
            {
                fire_tone(sh);
                let c = sh.clicks.fetch_add(1, Ordering::Relaxed) + 1;
                logger.push(format!("Silencio {:.1}s -> tono de despertar #{c}", silent_for.as_secs_f32()));
                last_sound = now;
                mute_until = now + Duration::from_millis(400);
            }
        }
    }
}

fn config_path() -> std::path::PathBuf {
    let base =
        std::env::var("APPDATA").unwrap_or_else(|_| std::env::temp_dir().to_string_lossy().into());
    std::path::Path::new(&base).join("s3-keepawake").join("config.txt")
}

#[derive(Clone)]
struct Settings {
    device: String,
    freq_hz: f32,
    click_ms: f32,
    amp_db: f32,
    silence_ms: u64,
    on: bool,
    autostart: bool,
}
impl Settings {
    fn defaults() -> Self {
        Self {
            device: String::new(),
            freq_hz: FREQ,
            click_ms: CLICK_MS,
            amp_db: 0.0,
            silence_ms: 8000,
            on: true,
            autostart: false,
        }
    }
    fn load() -> Self {
        let mut s = Self::defaults();
        if let Ok(txt) = std::fs::read_to_string(config_path()) {
            for line in txt.lines() {
                if let Some((k, v)) = line.split_once('=') {
                    let v = v.trim();
                    match k.trim() {
                        "device" => s.device = v.to_string(),
                        "freq_hz" => if let Ok(x) = v.parse() { s.freq_hz = x },
                        "click_ms" => if let Ok(x) = v.parse() { s.click_ms = x },
                        "amp_db" => if let Ok(x) = v.parse() { s.amp_db = x },
                        "silence_ms" => if let Ok(x) = v.parse() { s.silence_ms = x },
                        "on" => s.on = v == "1" || v.eq_ignore_ascii_case("true"),
                        "autostart" => s.autostart = v == "1" || v.eq_ignore_ascii_case("true"),
                        _ => {}
                    }
                }
            }
        }
        s
    }
    fn save(&self) {
        let p = config_path();
        if let Some(dir) = p.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        let body = format!(
            "device={}\nfreq_hz={}\nclick_ms={}\namp_db={}\nsilence_ms={}\non={}\nautostart={}\n",
            self.device, self.freq_hz, self.click_ms, self.amp_db, self.silence_ms,
            self.on as u8, self.autostart as u8
        );
        let _ = std::fs::write(p, body);
    }
}

/// Alta/baja en el inicio de Windows (clave Run del usuario). Usa reg.exe sin abrir consola.
fn set_autostart(enable: bool) {
    use std::os::windows::process::CommandExt;
    const RUN: &str = r"HKCU\Software\Microsoft\Windows\CurrentVersion\Run";
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    let exe = std::env::current_exe()
        .map(|p| p.to_string_lossy().to_string())
        .unwrap_or_default();
    let mut cmd = std::process::Command::new("reg");
    if enable {
        cmd.args(["add", RUN, "/v", "S3KeepAwake", "/t", "REG_SZ", "/d", &exe, "/f"]);
    } else {
        cmd.args(["delete", RUN, "/v", "S3KeepAwake", "/f"]);
    }
    let _ = cmd.creation_flags(CREATE_NO_WINDOW).output();
}

struct App {
    host: cpal::Host,
    sh: Arc<Shared>,
    target: Arc<Mutex<String>>,
    logger: Logger,
    device_names: Vec<String>,
    current: String,
    stream: Option<Stream>,
    thresh: f32,
    autostart: bool,
    dirty: bool,
    last_save: Instant,
    // bandeja del sistema
    tray: Option<tray_icon::TrayIcon>,
    tray_started: bool,
    want_show: Arc<AtomicBool>,
    want_quit: Arc<AtomicBool>,
    allow_close: bool,
}

/// Muestra la ventana usando la API de Windows directamente. Con la ventana oculta, eframe no
/// ejecuta update(), así que "Mostrar"/"Salir" de la bandeja no pueden depender de él.
/// `activate`: traerla al frente (Mostrar). Si es false, solo la hace visible sin foco (Salir),
/// para que eframe vuelva a ejecutar update() y cierre limpio quitando el ícono de la bandeja.
fn win_show(activate: bool) {
    use windows::core::w;
    use windows::Win32::UI::WindowsAndMessaging::{
        FindWindowW, SetForegroundWindow, ShowWindow, SW_RESTORE, SW_SHOWNOACTIVATE,
    };
    unsafe {
        if let Ok(h) = FindWindowW(None, w!("S3 Keep-Awake")) {
            let _ = ShowWindow(h, if activate { SW_RESTORE } else { SW_SHOWNOACTIVATE });
            if activate {
                let _ = SetForegroundWindow(h);
            }
        }
    }
}

/// Esconde la ventana con la API de Windows. Necesario porque, si se la mostró por fuera de
/// egui, éste cree que sigue oculta y descarta como redundante un nuevo Visible(false).
fn win_hide() {
    use windows::core::w;
    use windows::Win32::UI::WindowsAndMessaging::{FindWindowW, ShowWindow, SW_HIDE};
    unsafe {
        if let Ok(h) = FindWindowW(None, w!("S3 Keep-Awake")) {
            let _ = ShowWindow(h, SW_HIDE);
        }
    }
}

/// Ícono 32x32 para la bandeja (círculo verde con onda de sonido).
fn make_tray_icon() -> tray_icon::Icon {
    const N: u32 = 32;
    let mut px = vec![0u8; (N * N * 4) as usize];
    for y in 0..N as i32 {
        for x in 0..N as i32 {
            let d = (((x as f32 - 15.5).powi(2)) + ((y as f32 - 15.5).powi(2))).sqrt();
            if d <= 15.0 {
                let i = ((y as u32 * N + x as u32) * 4) as usize;
                let (mut r, mut g, mut b) = (30u8, 160u8, 90u8);
                let ring = |c: f32| (d - c).abs() < 1.3;
                if d < 3.2 || ring(7.5) || ring(11.5) {
                    r = 255;
                    g = 255;
                    b = 255;
                }
                px[i] = r;
                px[i + 1] = g;
                px[i + 2] = b;
                px[i + 3] = 255;
            }
        }
    }
    tray_icon::Icon::from_rgba(px, N, N).expect("icono")
}

impl App {
    fn switch_device(&mut self, name: String) {
        if name == self.current {
            return;
        }
        self.current = name.clone();
        *self.target.lock().unwrap() = name.clone();
        self.stream = None;
        match start_output(&self.host, &name, &self.sh, &self.logger) {
            Ok(s) => self.stream = Some(s),
            Err(e) => self.logger.push(format!("no se pudo abrir {name}: {e}")),
        }
        self.sh.dev_gen.fetch_add(1, Ordering::Relaxed);
        self.dirty = true;
    }

    fn current_settings(&self) -> Settings {
        let sh = &self.sh;
        Settings {
            device: self.current.clone(),
            freq_hz: f32::from_bits(sh.freq.load(Ordering::Relaxed)),
            click_ms: f32::from_bits(sh.click_ms.load(Ordering::Relaxed)),
            amp_db: 20.0 * f32::from_bits(sh.amp.load(Ordering::Relaxed)).max(1e-6).log10(),
            silence_ms: sh.silence_ms.load(Ordering::Relaxed),
            on: sh.on.load(Ordering::Relaxed),
            autostart: self.autostart,
        }
    }

    fn save_now(&mut self) {
        self.current_settings().save();
        self.dirty = false;
        self.last_save = Instant::now();
    }
}

impl eframe::App for App {
    fn update(&mut self, ctx: &eframe::egui::Context, _frame: &mut eframe::Frame) {
        use eframe::egui;

        // --- bandeja del sistema ---
        if self.tray.is_none() {
            let menu = tray_icon::menu::Menu::new();
            let show = tray_icon::menu::MenuItem::new("Mostrar ventana", true, None);
            let quit = tray_icon::menu::MenuItem::new("Salir", true, None);
            let _ = menu.append(&show);
            let _ = menu.append(&tray_icon::menu::PredefinedMenuItem::separator());
            let _ = menu.append(&quit);
            if let Ok(t) = tray_icon::TrayIconBuilder::new()
                .with_menu(Box::new(menu))
                .with_tooltip("S3 Keep-Awake")
                .with_icon(make_tray_icon())
                .build()
            {
                self.tray = Some(t);
            }
            if !self.tray_started {
                self.tray_started = true;
                let want_show = self.want_show.clone();
                let want_quit = self.want_quit.clone();
                let show_id = show.id().clone();
                let quit_id = quit.id().clone();
                let ctx2 = ctx.clone();
                std::thread::spawn(move || loop {
                    let mr = tray_icon::menu::MenuEvent::receiver();
                    while let Ok(ev) = mr.try_recv() {
                        if ev.id == show_id {
                            win_show(true);
                            want_show.store(true, Ordering::Relaxed);
                        } else if ev.id == quit_id {
                            want_quit.store(true, Ordering::Relaxed);
                            win_show(false); // despierta update() para cerrar limpio
                            // red de seguridad: si no cerró solo en 2 s, salir igual
                            std::thread::spawn(|| {
                                std::thread::sleep(Duration::from_secs(2));
                                std::process::exit(0);
                            });
                        }
                    }
                    let tr = tray_icon::TrayIconEvent::receiver();
                    while let Ok(ev) = tr.try_recv() {
                        if let tray_icon::TrayIconEvent::Click {
                            button: tray_icon::MouseButton::Left,
                            button_state: tray_icon::MouseButtonState::Up,
                            ..
                        } = ev
                        {
                            win_show(true);
                            want_show.store(true, Ordering::Relaxed);
                        }
                    }
                    // refresco continuo: mantiene vivo update() aunque la ventana esté oculta,
                    // así Mostrar/Salir y el autoguardado siempre se procesan.
                    ctx2.request_repaint();
                    std::thread::sleep(Duration::from_millis(150));
                });
            }
        }
        if self.want_show.swap(false, Ordering::Relaxed) {
            ctx.send_viewport_cmd(egui::ViewportCommand::Visible(true));
            ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
        }
        if self.want_quit.load(Ordering::Relaxed) {
            self.allow_close = true;
            self.save_now();
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
        }
        // cerrar con la X esconde a la bandeja (salvo que se pidió Salir)
        if ctx.input(|i| i.viewport().close_requested()) && !self.allow_close {
            self.save_now();
            ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
            ctx.send_viewport_cmd(egui::ViewportCommand::Visible(false));
            win_hide();
        }

        let sh = self.sh.clone();
        let mut switch_to: Option<String> = None;
        let mut changed_cfg = false;
        let mut set_autostart_to: Option<bool> = None;
        let mut save_pressed = false;
        let on = sh.on.load(Ordering::Relaxed);
        let playing = sh.playing.load(Ordering::Relaxed);
        let peak = f32::from_bits(sh.peak.load(Ordering::Relaxed));
        let silent = sh.silent_ms.load(Ordering::Relaxed) as f32 / 1000.0;
        let clicks = sh.clicks.load(Ordering::Relaxed);
        let sr = sh.sr.load(Ordering::Relaxed);

        egui::CentralPanel::default().show(ctx, |ui| {
            ui.heading("S3 Keep-Awake");
            ui.add_space(4.0);

            // Dispositivo
            ui.horizontal(|ui| {
                ui.label("Placa de los S3:");
                let mut sel = self.current.clone();
                egui::ComboBox::from_id_source("dev")
                    .selected_text(if sel.is_empty() { "(elegir)" } else { sel.as_str() })
                    .width(320.0)
                    .show_ui(ui, |ui| {
                        for n in &self.device_names {
                            ui.selectable_value(&mut sel, n.clone(), n.as_str());
                        }
                    });
                if sel != self.current {
                    switch_to = Some(sel);
                }
            });

            ui.add_space(6.0);
            ui.separator();

            // Estado
            ui.horizontal(|ui| {
                let (txt, col) = if playing {
                    ("● SONANDO", egui::Color32::from_rgb(40, 190, 90))
                } else {
                    ("○ en silencio", egui::Color32::GRAY)
                };
                let trig = sh.silence_ms.load(Ordering::Relaxed) as f32 / 1000.0;
                ui.colored_label(col, egui::RichText::new(txt).size(20.0).strong());
                ui.add_space(12.0);
                ui.label(format!("silencio: {silent:.1}s / dispara a {trig:.1}s"));
            });

            ui.add_space(4.0);
            ui.label(format!("Pico actual: {peak:.5}   (umbral {:.5})", self.thresh));
            ui.add(egui::ProgressBar::new((peak * 4.0).min(1.0)).show_percentage());
            ui.label(format!("Despertares: {clicks}    Sample rate: {sr} Hz"));

            if !sh.default_ok.load(Ordering::Relaxed) {
                ui.colored_label(
                    egui::Color32::from_rgb(220, 160, 60),
                    "⏸ En pausa: la salida por defecto de Windows no es esta placa.",
                );
            }

            ui.add_space(6.0);
            ui.separator();
            ui.label("Ajustes del tono que despierta (1 kHz los despierta):");

            // Frecuencia en kHz
            let mut khz = f32::from_bits(sh.freq.load(Ordering::Relaxed)) / 1000.0;
            if stepper(ui, "Frecuencia", &mut khz, 0.1, 20.0, 0.1, " kHz") {
                sh.freq.store((khz * 1000.0).to_bits(), Ordering::Relaxed);
                changed_cfg = true;
            }

            // Duración del tono
            let mut cms = f32::from_bits(sh.click_ms.load(Ordering::Relaxed));
            if stepper(ui, "Duración     ", &mut cms, 10.0, 1500.0, 10.0, " ms") {
                sh.click_ms.store(cms.to_bits(), Ordering::Relaxed);
                changed_cfg = true;
            }

            // Nivel en dBFS
            let cur_amp = f32::from_bits(sh.amp.load(Ordering::Relaxed)).max(1e-6);
            let mut db = 20.0 * cur_amp.log10();
            if stepper(ui, "Nivel          ", &mut db, -60.0, 12.0, 1.0, " dBFS") {
                sh.amp.store(10f32.powf(db / 20.0).to_bits(), Ordering::Relaxed);
                changed_cfg = true;
            }

            // Tiempo de disparo
            let mut trig_s = sh.silence_ms.load(Ordering::Relaxed) as f32 / 1000.0;
            if stepper(ui, "Disparo       ", &mut trig_s, 2.0, 15.0, 0.5, " s") {
                sh.silence_ms.store((trig_s * 1000.0) as u64, Ordering::Relaxed);
                changed_cfg = true;
            }

            if db > 0.0 {
                ui.colored_label(
                    egui::Color32::from_rgb(220, 160, 60),
                    "⚠ >0 dBFS recorta (clipping): no sube el nivel real.",
                );
            }
            ui.small("Buscá la frecuencia/duración/nivel mínimos que todavía los despierten.");

            ui.add_space(6.0);
            ui.horizontal(|ui| {
                if ui.button(if on { "⏸ Pausar" } else { "▶ Reanudar" }).clicked() {
                    sh.on.store(!on, Ordering::Relaxed);
                    self.logger.push(if on { "Pausado" } else { "Reanudado" });
                    changed_cfg = true;
                }
                if ui.button("Probar despertar (valores actuales)").clicked() {
                    fire_tone(&sh);
                    sh.clicks.fetch_add(1, Ordering::Relaxed);
                    self.logger.push("Tono manual");
                }
            });

            ui.horizontal(|ui| {
                let mut au = self.autostart;
                if ui.checkbox(&mut au, "Iniciar con Windows").changed() {
                    set_autostart_to = Some(au);
                    changed_cfg = true;
                }
                if ui.button("💾 Guardar ahora").clicked() {
                    save_pressed = true;
                }
            });
            ui.small("Se guarda solo al cambiar algo y al cerrar. La config se recuerda al reabrir.");

            ui.add_space(6.0);
            ui.separator();
            ui.label("Registro:");
            egui::ScrollArea::vertical()
                .auto_shrink([false, false])
                .stick_to_bottom(true)
                .show(ui, |ui| {
                    for line in self.logger.lines() {
                        ui.monospace(line);
                    }
                });
        });

        if let Some(name) = switch_to {
            self.switch_device(name);
        }
        if let Some(a) = set_autostart_to {
            self.autostart = a;
            set_autostart(a);
            self.logger.push(if a { "Inicio con Windows: ON" } else { "Inicio con Windows: OFF" });
        }
        if changed_cfg {
            self.dirty = true;
        }
        if save_pressed {
            self.save_now();
            self.logger.push("Config guardada");
        }
        if self.dirty && self.last_save.elapsed() >= Duration::from_millis(800) {
            self.save_now();
        }
        ctx.request_repaint_after(Duration::from_millis(150));
    }
}

fn main() -> Res<()> {
    // Si algo entra en pánico, dejar la causa en un archivo para diagnosticar.
    std::panic::set_hook(Box::new(|info| {
        let p = std::env::temp_dir().join("s3-keepawake-panic.log");
        let _ = std::fs::write(p, format!("{info}\n"));
    }));

    let args: Vec<String> = std::env::args().collect();
    let get = |k: &str| args.iter().position(|a| a == k).and_then(|i| args.get(i + 1)).cloned();
    let host = cpal::default_host();

    let device_names: Vec<String> = host
        .output_devices()
        .map(|it| it.filter_map(|d| d.name().ok()).collect())
        .unwrap_or_default();

    if args.iter().any(|a| a == "--list") {
        for n in &device_names {
            println!("{n}");
        }
        return Ok(());
    }

    let thresh: f32 = get("--thresh").and_then(|v| v.parse().ok()).unwrap_or(0.0001);

    let st = Settings::load();
    if st.autostart {
        set_autostart(true); // refresca la ruta del exe por si se movió
    }

    let current = Some(st.device.clone())
        .filter(|s| !s.is_empty() && device_names.iter().any(|n| n == s))
        .or_else(|| {
            device_names
                .iter()
                .find(|n| n.to_lowercase().contains("focusrite"))
                .cloned()
        })
        .or_else(|| host.default_output_device().and_then(|d| d.name().ok()))
        .unwrap_or_default();

    let logger = Logger::new();
    logger.push("Iniciado");

    let sh = Arc::new(Shared {
        on: AtomicBool::new(st.on),
        amp: AtomicU32::new(10f32.powf(st.amp_db / 20.0).to_bits()),
        freq: AtomicU32::new(st.freq_hz.to_bits()),
        click_ms: AtomicU32::new(st.click_ms.to_bits()),
        silence_ms: AtomicU64::new(st.silence_ms),
        tone_left: AtomicU64::new(0),
        tone_total: AtomicU64::new(0),
        sr: AtomicU32::new(48000),
        peak: AtomicU32::new(0),
        playing: AtomicBool::new(false),
        silent_ms: AtomicU64::new(0),
        clicks: AtomicU64::new(0),
        dev_gen: AtomicU64::new(0),
        default_ok: AtomicBool::new(true),
    });
    let target = Arc::new(Mutex::new(current.clone()));

    let stream = start_output(&host, &current, &sh, &logger).ok();
    spawn_monitor(sh.clone(), target.clone(), thresh, logger.clone());

    let app = App {
        host,
        sh,
        target,
        logger,
        device_names,
        current,
        stream,
        thresh,
        autostart: st.autostart,
        dirty: false,
        last_save: Instant::now(),
        tray: None,
        tray_started: false,
        want_show: Arc::new(AtomicBool::new(false)),
        want_quit: Arc::new(AtomicBool::new(false)),
        allow_close: false,
    };

    let options = eframe::NativeOptions {
        viewport: eframe::egui::ViewportBuilder::default()
            .with_inner_size([560.0, 480.0])
            .with_title("S3 Keep-Awake"),
        ..Default::default()
    };
    eframe::run_native("S3 Keep-Awake", options, Box::new(|_cc| Ok(Box::new(app))))
        .map_err(|e| format!("eframe: {e}"))?;
    Ok(())
}

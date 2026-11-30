//! Painel de configurações da transcrição (barra lateral).
//! O essencial fica à vista (modelo, idioma, tarefa, dispositivo); o resto vai para "Avançado".
//! O botão principal pertence a este painel, mas é posicionado pela janela no rodapé fixo da
//! barra lateral, para estar sempre visível.

use std::rc::Rc;

use gpui::{div, prelude::*, px, AnyElement, Div, Entity, Stateful, Window};
use serde_json::{json, Map, Value};

use super::main_window::MainWindow;
use super::menu::{combo_menu, MenuItem};
use super::text_input::{InputEvent, TextInput};
use super::theme::t;
use super::widgets::*;
use crate::app_core::gpu_monitor::is_cuda_available;
use crate::config as app_config;
use crate::paths;
use crate::pipeline::vocabulary;
use crate::pipeline::models::{download_mb, estimate_vram_mb, is_model_ready, speed_estimate, translation_model, MODEL_LIST, NO_TRANSLATE};
use crate::tr;
use crate::utils::i18n::tr;

/// (código, nome em inglês, nome nativo)
pub const WHISPER_LANGUAGES: &[(&str, &str, &str)] = &[
    ("en", "English", "English"), ("zh", "Chinese", "中文"), ("de", "German", "Deutsch"),
    ("es", "Spanish", "Español"), ("ru", "Russian", "Русский"), ("ko", "Korean", "한국어"),
    ("fr", "French", "Français"), ("ja", "Japanese", "日本語"), ("pt", "Portuguese", "Português"),
    ("tr", "Turkish", "Türkçe"), ("pl", "Polish", "Polski"), ("ca", "Catalan", "Català"),
    ("nl", "Dutch", "Nederlands"), ("ar", "Arabic", "العربية"), ("sv", "Swedish", "Svenska"),
    ("it", "Italian", "Italiano"), ("id", "Indonesian", "Indonesia"), ("hi", "Hindi", "हिन्दी"),
    ("fi", "Finnish", "Suomi"), ("vi", "Vietnamese", "Tiếng Việt"), ("he", "Hebrew", "עברית"),
    ("uk", "Ukrainian", "Українська"), ("el", "Greek", "Ελληνικά"), ("ms", "Malay", "Melayu"),
    ("cs", "Czech", "Čeština"), ("ro", "Romanian", "Română"), ("da", "Danish", "Dansk"),
    ("hu", "Hungarian", "Magyar"), ("ta", "Tamil", "தமிழ்"), ("no", "Norwegian", "Norsk bokmål"),
    ("th", "Thai", "ไทย"), ("ur", "Urdu", "اردو"), ("hr", "Croatian", "Hrvatski"),
    ("bg", "Bulgarian", "Български"), ("lt", "Lithuanian", "Lietuvių"), ("la", "Latin", "Latin"),
    ("mi", "Maori", "Māori"), ("ml", "Malayalam", "മലയാളം"), ("cy", "Welsh", "Cymraeg"),
    ("sk", "Slovak", "Slovenčina"), ("te", "Telugu", "తెలుగు"), ("fa", "Persian", "فارسی"),
    ("lv", "Latvian", "Latviešu"), ("bn", "Bengali", "বাংলা"), ("sr", "Serbian", "Српски"),
    ("az", "Azerbaijani", "Azərbaycan"), ("sl", "Slovenian", "Slovenščina"), ("kn", "Kannada", "ಕನ್ನಡ"),
    ("et", "Estonian", "Eesti"), ("mk", "Macedonian", "Македонски"), ("br", "Breton", "Brezhoneg"),
    ("eu", "Basque", "Euskara"), ("is", "Icelandic", "Íslenska"), ("hy", "Armenian", "Հայերեն"),
    ("ne", "Nepali", "नेपाली"), ("mn", "Mongolian", "Монгол"), ("bs", "Bosnian", "Bosanski"),
    ("kk", "Kazakh", "Қазақ тілі"), ("sq", "Albanian", "Shqip"), ("sw", "Swahili", "Kiswahili"),
    ("gl", "Galician", "Galego"), ("mr", "Marathi", "मराठी"), ("pa", "Panjabi", "ਪੰਜਾਬੀ"),
    ("si", "Sinhala", "සිංහල"), ("km", "Khmer", "ខ្មែរ"), ("sn", "Shona", "ChiShona"),
    ("yo", "Yoruba", "Èdè Yorùbá"), ("so", "Somali", "Soomaali"), ("af", "Afrikaans", "Afrikaans"),
    ("oc", "Occitan", "Occitan"), ("ka", "Georgian", "ქართული"), ("be", "Belarusian", "Беларуская"),
    ("tg", "Tajik", "Тоҷикӣ"), ("sd", "Sindhi", "سنڌي"), ("gu", "Gujarati", "ગુજરાતી"),
    ("am", "Amharic", "አማርኛ"), ("yi", "Yiddish", "ייִדיש"), ("lo", "Lao", "ລາວ"),
    ("uz", "Uzbek", "O‘zbek"), ("fo", "Faroese", "Føroyskt"), ("ht", "Haitian", "Haitian"),
    ("ps", "Pashto", "پښتو"), ("tk", "Turkmen", "Türkmen dili"), ("nn", "Nynorsk", "Norsk nynorsk"),
    ("mt", "Maltese", "Malti"), ("sa", "Sanskrit", "संस्कृत भाषा"), ("lb", "Luxembourgish", "Lëtzebuergesch"),
    ("my", "Myanmar", "မြန်မာ"), ("bo", "Tibetan", "བོད་སྐད་"), ("tl", "Tagalog", "Tagalog"),
    ("mg", "Malagasy", "Malagasy"), ("as", "Assamese", "অসমীয়া"), ("tt", "Tatar", "Татар"),
    ("haw", "Hawaiian", "ʻŌlelo Hawaiʻi"), ("ln", "Lingala", "Lingála"), ("ha", "Hausa", "Hausa"),
    ("ba", "Bashkir", "Bashkir"), ("jw", "Javanese", "Basa Jawa"), ("su", "Sundanese", "Basa Sunda"),
];

const TOP_LANGS: &[&str] = &["pt", "en", "es", "fr", "de", "it", "ja", "zh", "ru", "ko"];
const PRECISIONS: &[(&str, &str)] = &[("float16", "prec_fp16"), ("int8_float16", "prec_int8_fp16"), ("int8", "prec_int8")];

pub fn language_name(code: &str) -> String {
    WHISPER_LANGUAGES.iter().find(|l| l.0 == code).map(|l| crate::utils::arabic::shape(l.2)).unwrap_or_else(|| code.to_string())
}

fn english_name(code: &str) -> &'static str {
    WHISPER_LANGUAGES.iter().find(|l| l.0 == code).map(|l| l.1).unwrap_or("")
}

fn fmt_mb(mb: u64) -> String {
    if mb >= 1024 {
        format!("{:.1} GB", mb as f64 / 1024.0)
    } else {
        format!("{mb} MB")
    }
}

pub struct ConfigPanel {
    pub model: String,
    pub language: Option<String>,
    pub task: String,
    pub device: String,
    pub compute: String,
    pub vad: bool,
    pub beam: i64,
    pub temperature: f64,
    pub diarize: bool,
    pub num_speakers: String,
    pub refine: bool,
    /// Vocabulário do usuário, como digitado (ver `pipeline::vocabulary`).
    pub vocabulary: String,
    pub advanced_open: bool,
    pub cuda: bool,
    pub transcribing: bool,
    pub file_loaded: bool,
    pub queue_count: usize,
}

impl ConfigPanel {
    pub fn new() -> Self {
        let cuda = is_cuda_available();
        let cfg = app_config::load();
        let s = |k: &str, d: &str| cfg.get(k).and_then(|v| v.as_str()).unwrap_or(d).to_string();
        let mut model = s("model_size", "large-v3-turbo");
        if !MODEL_LIST.contains(&model.as_str()) {
            model = "large-v3-turbo".into();
        }
        let language = cfg.get("language").and_then(|v| v.as_str()).filter(|c| WHISPER_LANGUAGES.iter().any(|l| l.0 == *c)).map(|s| s.to_string());
        let mut device = s("device", "cuda");
        if device == "cuda" && !cuda {
            device = "cpu".into();
        }
        let mut compute = s("compute_type", "float16");
        if !PRECISIONS.iter().any(|p| p.0 == compute) {
            compute = "float16".into();
        }
        let mut p = Self {
            model,
            language,
            task: if s("task", "transcribe") == "translate" { "translate".into() } else { "transcribe".into() },
            device,
            compute,
            vad: cfg.get("vad_filter").and_then(|v| v.as_bool()).unwrap_or(true),
            beam: cfg.get("beam_size").and_then(|v| v.as_i64()).unwrap_or(5).clamp(1, 10),
            temperature: cfg.get("temperature").and_then(|v| v.as_f64()).unwrap_or(0.0).clamp(0.0, 1.0),
            diarize: false,
            num_speakers: "0".into(),
            refine: cfg.get("refine").and_then(|v| v.as_bool()).unwrap_or(true),
            vocabulary: s(vocabulary::KEY, ""),
            advanced_open: false,
            cuda,
            transcribing: false,
            file_loaded: false,
            queue_count: 0,
        };
        p.apply_speakers(&cfg);
        p.on_model_changed();
        p
    }

    fn apply_speakers(&mut self, cfg: &Map<String, Value>) {
        self.diarize = cfg.get("diarize").and_then(|v| v.as_bool()).unwrap_or(false);
        let n = cfg.get("num_speakers").and_then(|v| v.as_i64()).unwrap_or(0).to_string();
        self.num_speakers = if ["0", "2", "3", "4", "5"].contains(&n.as_str()) { n } else { "0".into() };
    }

    pub fn get_config_dict(&self) -> Map<String, Value> {
        let mut m = Map::new();
        m.insert("model_size".into(), json!(self.model));
        m.insert("language".into(), self.language.clone().map(Value::String).unwrap_or(Value::Null));
        m.insert("task".into(), json!(self.task));
        m.insert("device".into(), json!(self.device));
        m.insert("compute_type".into(), json!(self.compute));
        m.insert("vad_filter".into(), json!(self.vad));
        m.insert("beam_size".into(), json!(self.beam));
        m.insert("temperature".into(), json!((self.temperature * 10.0).round() / 10.0));
        m.insert("diarize".into(), json!(self.diarize));
        m.insert("num_speakers".into(), json!(if self.diarize { self.num_speakers.parse::<i64>().unwrap_or(0) } else { 0 }));
        m.insert("speaker_label".into(), json!(tr("speaker_n")));
        m.insert("refine".into(), json!(self.refine));
        m.insert(vocabulary::KEY.into(), json!(self.vocabulary.trim()));
        m
    }

    /// Mostra a configuração de um job retomado.
    pub fn apply_config(&mut self, cfg: &Map<String, Value>) {
        if let Some(m) = cfg.get("model_size").and_then(|v| v.as_str()) {
            if MODEL_LIST.contains(&m) {
                self.model = m.to_string();
            }
        }
        match cfg.get("language") {
            Some(Value::String(c)) if WHISPER_LANGUAGES.iter().any(|l| l.0 == c) => self.language = Some(c.clone()),
            Some(Value::Null) => self.language = None,
            _ => {}
        }
        if let Some(c) = cfg.get("compute_type").and_then(|v| v.as_str()) {
            if PRECISIONS.iter().any(|p| p.0 == c) {
                self.compute = c.to_string();
            }
        }
        let dev = cfg.get("device").and_then(|v| v.as_str()).unwrap_or("cuda");
        self.device = if dev == "cpu" || !self.cuda { "cpu".into() } else { "cuda".into() };
        self.task = if cfg.get("task").and_then(|v| v.as_str()) == Some("translate") { "translate".into() } else { "transcribe".into() };
        self.vad = cfg.get("vad_filter").and_then(|v| v.as_bool()).unwrap_or(true);
        self.beam = cfg.get("beam_size").and_then(|v| v.as_i64()).filter(|v| *v > 0).unwrap_or(5).clamp(1, 10);
        self.temperature = cfg.get("temperature").and_then(|v| v.as_f64()).unwrap_or(0.0).clamp(0.0, 1.0);
        self.apply_speakers(cfg);
        self.refine = cfg.get("refine").and_then(|v| v.as_bool()).unwrap_or(true);
        self.vocabulary = cfg.get(vocabulary::KEY).and_then(|v| v.as_str()).unwrap_or("").to_string();
        self.on_model_changed();
    }

    pub fn set_cuda_available(&mut self, ok: bool) {
        self.cuda = ok;
        if ok {
            self.device = "cuda".into();
        }
    }

    pub fn on_model_changed(&mut self) {}

    /// (texto, habilitado, dica)
    pub fn start_state(&self) -> (String, bool, String) {
        if self.transcribing {
            return (tr("transcribing"), false, String::new());
        }
        let total = self.queue_count + usize::from(self.file_loaded);
        let text = if total > 1 { tr!("transcribe_n_files", count = total) } else { tr("transcribe_action") };
        (text, total > 0, if total > 0 { String::new() } else { tr("no_file_msg") })
    }
}

fn field(label: &str, control: impl IntoElement) -> Div {
    div().flex().flex_col().gap(px(7.)).child(field_label(label.to_string())).child(control)
}

fn model_items() -> Vec<MenuItem> {
    let root = paths::models_dir();
    MODEL_LIST
        .iter()
        .map(|m| {
            let model = m.to_string();
            let ready = is_model_ready(&root, m);
            let label = if ready { model.clone() } else { format!("{model}   ·   {}", tr!("download_size", size = fmt_mb(download_mb(m)))) };
            let vram = estimate_vram_mb(m, "float16", 8) as f64 / 1024.0;
            let mut tipt = tr!("model_tip", vram = format!("{vram:.1}"), speed = format!("{:.0}", speed_estimate(m)));
            if !ready {
                tipt.push('\n');
                tipt.push_str(&tr!("model_needs_download", size = download_mb(m)));
            }
            let mm = model.clone();
            MenuItem::new(
                label,
                act(move |this, _w, cx| {
                    this.config.model = mm.clone();
                    this.config.on_model_changed();
                    cx.notify();
                }),
            )
            .tip(tipt)
        })
        .collect()
}

fn model_label(m: &str) -> String {
    if is_model_ready(&paths::models_dir(), m) {
        m.to_string()
    } else {
        format!("{m}   ·   {}", tr!("download_size", size = fmt_mb(download_mb(m))))
    }
}

fn language_items() -> Vec<MenuItem> {
    let mk = |code: Option<&str>, label: String| {
        let c = code.map(|s| s.to_string());
        let mut it = MenuItem::new(
            label,
            act(move |this, _w, cx| {
                this.config.language = c.clone();
                cx.notify();
            }),
        );
        if let Some(code) = code {
            it = it.tip(english_name(code));
        }
        it
    };
    let mut items = vec![mk(None, tr("auto_detect"))];
    for c in TOP_LANGS {
        items.push(mk(Some(c), language_name(c)));
    }
    items.push(MenuItem::sep());
    let mut rest: Vec<(&str, String)> =
        WHISPER_LANGUAGES.iter().filter(|l| !TOP_LANGS.contains(&l.0)).map(|l| (l.0, language_name(l.0))).collect();
    rest.sort_by_key(|(_, n)| n.to_lowercase());
    for (c, n) in rest {
        items.push(mk(Some(c), n));
    }
    items
}

fn open_combo(id: &'static str, items: impl Fn() -> Vec<MenuItem> + 'static, max: usize) -> Act {
    act(move |this, _w, cx| {
        let mut items = items();
        // marca o item atual
        let cur = match id {
            "cfg#model" => model_label(&this.config.model),
            "cfg#lang" => this.config.language.as_deref().map(language_name).unwrap_or_else(|| tr("auto_detect")),
            _ => PRECISIONS.iter().find(|p| p.0 == this.config.compute).map(|p| tr(p.1)).unwrap_or_default(),
        };
        for it in items.iter_mut() {
            if !it.separator {
                it.checked = Some(it.label == cur);
            }
        }
        this.menu = combo_menu(&this.ui, id, items, max);
        cx.notify();
    })
}

/// Campo de texto do vocabulário, criado pela janela (precisa de uma entidade).
pub fn vocabulary_input(window: &mut Window, cx: &mut Cx, text: &str) -> Entity<TextInput> {
    let input = cx.new(|cx| {
        let mut i = TextInput::new(cx, tr("vocabulary_placeholder")).multiline();
        i.set_text(text.to_string(), cx);
        i
    });
    cx.subscribe_in(&input, window, |this: &mut MainWindow, inp, ev: &InputEvent, window, cx| match ev {
        InputEvent::Changed => {
            let t = inp.read(cx).text();
            this.config.vocabulary = if t.chars().count() > vocabulary::MAX_CHARS {
                let cut: String = t.chars().take(vocabulary::MAX_CHARS).collect();
                inp.update(cx, |i, cx| i.set_text(cut.clone(), cx));
                cut
            } else {
                t
            };
            cx.notify();
        }
        // Enter e Esc só saem do campo: a lista é separada por vírgulas ou quebras de linha (Shift+Enter).
        InputEvent::Submit | InputEvent::Cancel => {
            window.focus(&this.focus);
            cx.notify();
        }
        _ => {}
    })
    .detach();
    input
}

/// Corpo do painel (sem o botão principal).
pub fn render(this: &mut MainWindow, window: &Window, cx: &mut Cx) -> AnyElement {
    let th = t();
    let c = &this.config;
    let en = !c.transcribing;
    let model = c.model.clone();
    let ready = is_model_ready(&paths::models_dir(), &model);
    let vram = estimate_vram_mb(&model, "float16", 8) as f64 / 1024.0;
    let model_text = model_label(&model);
    let lang_text = c.language.as_deref().map(language_name).unwrap_or_else(|| tr("auto_detect"));
    let task = c.task.clone();
    let device = c.device.clone();
    let cuda = c.cuda;
    let (diar, spk, refine, vad) = (c.diarize, c.num_speakers.clone(), c.refine, c.vad);
    let adv_open = c.advanced_open;
    let compute_text = PRECISIONS.iter().find(|p| p.0 == c.compute).map(|p| tr(p.1)).unwrap_or_default();
    let beam = c.beam;
    let temp = c.temperature;
    let no_tr = NO_TRANSLATE.contains(&model.as_str());

    let ui = &mut this.ui;
    // ---- modelo
    let chip_el = if ready {
        chip(tr("downloaded"), ChipKind::Success)
    } else {
        chip(tr!("download_size", size = fmt_mb(download_mb(&model))), ChipKind::Accent)
    };
    let model_hint = tr!("model_hint", vram = format!("{vram:.1}"), speed = format!("{:.0}", speed_estimate(&model)));
    let model_combo = combo_box(ui, cx, "cfg#model", &model_text, en, "", open_combo("cfg#model", model_items, 12));
    let model_field = field(&tr("model"), model_combo).child(
        div().flex().gap(px(8.)).items_start().child(chip_el).child(div().flex_1().min_w_0().child(hint(model_hint))),
    );
    // ---- idioma
    let lang_combo = combo_box(ui, cx, "cfg#lang", &lang_text, en, "", open_combo("cfg#lang", language_items, 16));
    let lang_field = field(&tr("language"), lang_combo);
    // ---- vocabulário
    let vocab = this.vocab.clone();
    let vocab_focused = vocab.read(cx).is_focused(window);
    vocab.update(cx, |i, _| i.disabled = !en);
    let vocab_box = with_tip(
        line_edit_frame(ui, cx, "cfg#vocab", vocab_focused, en)
            .h_auto()
            .min_h(px(34.))
            .py(px(7.))
            .items_start()
            .child(div().flex_1().min_w(px(0.)).child(vocab)),
        tr("vocabulary_tip"),
    );
    let vocab_field = field(&tr("vocabulary"), vocab_box);
    // ---- tarefa
    let task_dis: Vec<(String, String)> = vec![];
    let task_seg = segmented(
        ui,
        cx,
        "cfg#task",
        &[("transcribe".into(), tr("transcribe")), ("translate".into(), tr("task_translate_short"))],
        &task,
        &task_dis,
        en,
        Rc::new(|this, k, _w, cx| {
            this.config.task = k.to_string();
            cx.notify();
        }),
    );
    let mut task_field = field(&tr("task"), task_seg);
    if no_tr && task == "translate" {
        let tm = translation_model(&model, device == "cuda" && cuda);
        let mut msg = tr!("translate_uses_model", model = model, other = tm);
        if !is_model_ready(&paths::models_dir(), tm) {
            msg = format!("{msg} {}", tr!("model_needs_download", size = download_mb(tm)));
        }
        task_field = task_field.child(hint(msg));
    }
    // ---- dispositivo
    let dev_dis: Vec<(String, String)> = if cuda { vec![] } else { vec![("cuda".into(), tr("gpu_cpu_mode"))] };
    let dev_seg = with_tip(
        segmented(
            ui,
            cx,
            "cfg#device",
            &[("cuda".into(), "GPU".into()), ("cpu".into(), "CPU".into())],
            &device,
            &dev_dis,
            en,
            Rc::new(|this, k, _w, cx| {
                this.config.device = k.to_string();
                cx.notify();
            }),
        ),
        tr("device_tip"),
    );
    let dev_field = field(&tr("device"), dev_seg);
    // ---- falantes
    let diar_row = switch_row(
        ui,
        cx,
        "cfg#diar",
        &tr("diarize"),
        &tr("diarize_desc"),
        diar,
        en,
        &tr("diarize_tip"),
        act(|this, _w, cx| {
            this.config.diarize = !this.config.diarize;
            cx.notify();
        }),
    );
    let spk_seg = with_tip(
        segmented(
            ui,
            cx,
            "cfg#spk",
            &[
                ("0".into(), tr("auto_short")),
                ("2".into(), "2".into()),
                ("3".into(), "3".into()),
                ("4".into(), "4".into()),
                ("5".into(), "5".into()),
            ],
            &spk,
            &[],
            en,
            Rc::new(|this, k, _w, cx| {
                this.config.num_speakers = k.to_string();
                cx.notify();
            }),
        ),
        tr("num_speakers_tip"),
    );
    let count_w = div().flex().flex_col().pt(px(2.)).gap(px(6.)).child(field_label(tr("num_speakers"))).child(spk_seg);
    let spk_rev = reveal(ui, "cfg#spkrev", diar, count_w);
    let spk_block = div().flex().flex_col().gap(px(8.)).child(diar_row).child(spk_rev);
    // ---- refinamento
    let refine_row = switch_row(
        ui,
        cx,
        "cfg#refine",
        &tr("refine"),
        &tr("refine_desc"),
        refine && task != "translate",
        en && task != "translate",
        &tr("refine_tip"),
        act(|this, _w, cx| {
            this.config.refine = !this.config.refine;
            cx.notify();
        }),
    );
    // ---- avançado
    let adv_head = collapse_header(
        ui,
        cx,
        "cfg#adv",
        &tr("advanced"),
        adv_open,
        act(|this, _w, cx| {
            this.config.advanced_open = !this.config.advanced_open;
            cx.notify();
        }),
    );
    let vad_row = switch_row(
        ui,
        cx,
        "cfg#vad",
        &tr("vad_short"),
        &tr("vad_desc"),
        vad,
        en,
        &tr("vad_tip"),
        act(|this, _w, cx| {
            this.config.vad = !this.config.vad;
            cx.notify();
        }),
    );
    let prec_items = || -> Vec<MenuItem> {
        PRECISIONS
            .iter()
            .map(|(k, key)| {
                let k = k.to_string();
                MenuItem::new(
                    tr(key),
                    act(move |this, _w, cx| {
                        this.config.compute = k.clone();
                        cx.notify();
                    }),
                )
            })
            .collect()
    };
    let prec_combo = combo_box(ui, cx, "cfg#prec", &compute_text, en, &tr("precision_tip"), open_combo("cfg#prec", prec_items, 0));
    let beam_spin = spin_box(
        cx,
        "cfg#beam",
        &beam.to_string(),
        en,
        &tr("beam_tip"),
        act(|this, _w, cx| {
            this.config.beam = (this.config.beam + 1).min(10);
            cx.notify();
        }),
        act(|this, _w, cx| {
            this.config.beam = (this.config.beam - 1).max(1);
            cx.notify();
        }),
    );
    let temp_spin = spin_box(
        cx,
        "cfg#temp",
        &format!("{temp:.1}"),
        en,
        &tr("temperature_tip"),
        act(|this, _w, cx| {
            this.config.temperature = ((this.config.temperature * 10.0).round() + 1.0).min(10.0) / 10.0;
            cx.notify();
        }),
        act(|this, _w, cx| {
            this.config.temperature = ((this.config.temperature * 10.0).round() - 1.0).max(0.0) / 10.0;
            cx.notify();
        }),
    );
    let pair = div()
        .flex()
        .gap(px(12.))
        .child(field(&tr("beam_size"), beam_spin).flex_1())
        .child(field(&tr("temperature"), temp_spin).flex_1());
    let adv_body = div().flex().flex_col().gap(px(14.)).child(vad_row).child(field(&tr("precision"), prec_combo)).child(pair);
    let adv = div().flex().flex_col().child(adv_head).child(collapsible_body(ui, "cfg#advbody", adv_open, adv_body));

    let _ = th;
    div()
        .flex()
        .flex_col()
        .gap(px(18.))
        .child(model_field)
        .child(lang_field)
        .child(vocab_field)
        .child(task_field)
        .child(dev_field)
        .child(spk_block)
        .child(refine_row)
        .child(adv)
        .into_any_element()
}

/// Botão "Transcrever" (Ctrl+Enter).
pub fn start_button(this: &mut MainWindow, cx: &mut Cx) -> Stateful<Div> {
    let (text, enabled, tipt) = this.config.start_state();
    primary_button(
        &mut this.ui,
        cx,
        "cfg#start",
        &text,
        Some("sparkle"),
        "Ctrl+Enter",
        46.,
        enabled,
        &tipt,
        act(|this, w, cx| this.on_start_clicked(w, cx)),
    )
}

//! Splash screen, "How to use" guide and the author profile.
use zdive_core::SpeechEngineKind;
use zdive_voice::tiny;
use super::*;

const AUTHOR: &str = "Jobayet Ahmmed";
const ROLE: &str = "e-Commerce Automation Engineer";
const PLACE: &str = "Rajshahi, Bangladesh";
/// The MIT notice has to travel with every copy of the app.
const NOTICES: &str = include_str!("../../../../THIRD_PARTY_NOTICES.txt");
/// (key, label, what is shown, link)
const LINKS: [(&str, &str, &str, &str); 4] = [
    ("link-facebook", "Facebook", "facebook.com/jobayettushar99", "https://www.facebook.com/jobayettushar99/"),
    ("link-linkedin", "LinkedIn", "linkedin.com/in/jobayettushar", "https://www.linkedin.com/in/jobayettushar/"),
    ("link-github", "GitHub", "github.com/jatcse1999", "https://github.com/jatcse1999/"),
    ("link-whatsapp", "WhatsApp", "+880 1300-846741", "https://wa.me/8801300846741"),
];

/// How long the splash stays up. The app keeps loading behind it and a click ends it early.
pub(super) const SPLASH_SECONDS: f32 = 1.3;

fn line(value: impl AsRef<str>, size: f32, weight: f32, color: Color) -> El {
    text(value).font(inter_style(size, weight).lh((size * 1.45).round())).color(color)
}

/// Overshoots once and lands, like the window's own springs.
fn spring(t: f32, from: f32) -> f32 {
    let x = t - from;
    if x <= 0. { 0. } else { 1. - (-9. * x).exp() * (13. * x).cos() }
}

/// A drop of sound: it lands, its rings fill the window, the name jumps out and the stage opens.
pub(super) fn splash(t: f32) -> El {
    let ease = |from: f32, over: f32| 1. - (1. - ((t - from) / over).clamp(0., 1.)).powi(4);
    let (w, h) = (1140., 686.);
    let disc = |d: f32, fill: Color| el().absolute(w / 2. - d / 2., h / 2. - 34. - d / 2.).size(d, d).radius(d / 2.).fill(fill);
    let flood = ease(0.10, 0.62);
    let leave = ((t - (SPLASH_SECONDS - 0.26)) / 0.26).clamp(0., 1.).powi(2);
    let mut stage = el().absolute(0., 0.).size(w, h)
        .child(disc(1500. * flood, Color::srgb(0x0E5F4C)))
        .child(disc(1500. * ease(0.17, 0.66), Color::srgb(0x17A68C)))
        .child(disc(1500. * ease(0.24, 0.70), accent()));
    for i in 0..3 {
        let p = ease(0.42 + 0.09 * i as f32, 0.75);
        if p <= 0. { continue; }
        let d = 150. + 620. * p;
        stage = stage.child(el().absolute(w / 2. - d / 2., h / 2. - 34. - d / 2.).size(d, d).radius(d / 2.)
            .border(10. * (1. - p), on_accent().alpha(0.55 * (1. - p))));
    }
    let pop = spring(t, 0.16);
    let mark = 128.;
    stage = stage.child(el().absolute(w / 2. - mark / 2., h / 2. - 34. - mark / 2.).size(mark, mark)
        .scale((0.05 + 0.95 * pop).max(0.05)).opacity(ease(0.12, 0.12)).child(logo(mark)));
    let mut name = row().absolute(0., h / 2. + 44.).w(w).justify_center();
    for (i, letter) in ["Z", "d", "i", "v", "e"].into_iter().enumerate() {
        let from = 0.34 + 0.045 * i as f32;
        let p = spring(t, from);
        name = name.child(rune::text(letter).font(TextStyle::new(74., 760.).tracking(-3.4).lh(84.)).color(on_accent())
            .offset(0., (1. - p) * 90.).scale((0.3 + 0.7 * p).max(0.05)).opacity(ease(from, 0.1)));
    }
    let credit = row().absolute(0., h - 62.).w(w).justify_center().opacity(ease(0.62, 0.3))
        .child(rune::text(format!("Zdive edition by {AUTHOR}")).font(inter_style(13., 620.).lh(18.)).color(on_accent().alpha(0.72)));
    row().key("splash").w_full().h_full().center().fill(bg_void()).clip_rounded(0.1)
        .on_press(|s: &mut CompanionState| s.splash = None)
        .child(el().size(w, h).opacity(1. - leave).scale(1. + 0.10 * leave)
            .child(stage).child(name).child(credit))
}

pub(super) fn page(title: &str, subtitle: &str) -> El {
    col().grow(1.).shrink().min_h(0.).w_full().px(28.).py(22.).gap(16.)
        .scroll(ScrollSpec::default())
        .child(col().gap(2.)
            .child(text(title).font(big_style(28., 700.).lh(36.)).color(text_primary()))
            .child(line(subtitle, 13., 400., text_muted())))
}

fn step(number: usize, title: &str, body: &str) -> El {
    row().w_full().gap(12.)
        .child(row().size(24., 24.).radius(12.).center().fill(accent().alpha(0.16))
            .child(line(number.to_string(), 12., 650., accent())))
        .child(col().grow(1.).shrink().min_w(0.).gap(2.)
            .child(line(title, 13., 600., text_primary()))
            .child(line(body, 12., 400., text_muted()).wrap()))
}

fn key_row(keys: &str, action: &str) -> El {
    row().w_full().gap(12.).items_center()
        .child(row().w(150.).child(pill_badge(keys, text_primary())))
        .child(line(action, 12., 400., text_muted()).wrap().grow(1.).shrink().min_w(0.))
}

pub(super) fn guide(s: &CompanionState) -> El {
    let hotkeys = &s.cfg_snapshot.hotkeys;
    let mic = hotkeys.toggle_notch.clone();
    let start = col().w_full().gap(12.)
        .child(step(1, "Connect an AI account",
            "Open Settings, then Providers. Pick ChatGPT (Codex), Claude Code or another provider and sign in. You can use an API key instead."))
        .child(step(2, "Install voice, or just type",
            "Open Settings, then Language, and add the languages you speak (30 to 40 MB each). You can skip voice and type."))
        .child(step(3, "Give a task",
            &trf("Press {} and speak, or type in the box at the bottom of the window.", &mic)))
        .child(step(4, "Watch, correct or stop",
            "The bar at the top of the screen shows each step. Speak again to change the task. Press Esc to stop."));
    let mut samples = row().w_full().flex_wrap().gap(8.);
    for (i, sample) in shell::SAMPLES.into_iter().enumerate() {
        samples = samples.child(row().key(format!("sample-{i}")).px(14.).py(8.).radius(17.)
            .fill(bg_elevated()).border(1., border_subtle()).hover(bg_hover())
            .on_press(move |s: &mut CompanionState| {
                s.goal_edit = TextEdit::new(sample);
                s.tab = ActiveTab::Timeline;
                s.home = true;
            })
            .child(line(sample, 12., 450., text_primary())));
    }
    let keys = col().w_full().gap(8.)
        .child(key_row(&mic, "Turn the microphone on or off"))
        .child(key_row(&hotkeys.dictation, "Dictate: type what you say into the app you are using. Press again to stop"))
        .child(key_row("Esc", "Stop the current task"))
        .child(key_row(&hotkeys.dive_lens, "Dive Lens: pin the control under your pointer, then ask about it"))
        .child(key_row("“Scratch that”", "Drop the current task and go back to the previous one"));
    let safe = col().w_full().gap(6.)
        .child(line("Zdive can send screen text and screenshots to the AI provider you choose. Close banking, password and private pages first.",
            12., 400., text_muted()).wrap())
        .child(line("Avoid using the mouse while Zdive is clicking or drawing. Check important messages before they are sent.",
            12., 400., text_muted()).wrap());
    page("How to use", "Four steps to your first task.")
        .child(section_card("Get started", start))
        .child(section_card("Try one of these", col().w_full().gap(10.).child(samples)
            .child(line("Click one to put it in the task box.", 11.5, 400., text_dim()))))
        .child(section_card("Shortcuts", keys))
        .child(section_card("Stay safe", safe))
}

fn link_row(key: &'static str, label: &'static str, shown: &'static str, url: &'static str) -> El {
    row().key(key).w_full().h(50.).px(18.).gap(12.).items_center().radius(16.).press_scale(0.985)
        .fill(bg_elevated()).border(1., border_subtle()).hover(bg_hover())
        .role("button").label(label)
        .on_press(move |s: &mut CompanionState| {
            if let Err(err) = zdive_cursor::AppCatalog::open_url(url) {
                s.toast = Some(format!("Could not open {label}: {err}"));
            }
        })
        .child(line(label, 13., 600., text_primary()).w(96.))
        .child(line(shown, 12.5, 400., text_muted()).truncate().grow(1.).shrink().min_w(0.))
        .child(line("Open", 12., 550., accent()))
}

/// Writes the notices beside the settings and opens them in the default text app.
fn open_notices() -> anyhow::Result<()> {
    let path = zdive_core::AppConfig::config_path().with_file_name("THIRD_PARTY_NOTICES.txt");
    if let Some(dir) = path.parent() { std::fs::create_dir_all(dir)?; }
    std::fs::write(&path, NOTICES)?;
    zdive_cursor::AppCatalog::open_path(&path.to_string_lossy())?;
    Ok(())
}

pub(super) fn about(s: &CompanionState) -> El {
    let author = row().w_full().gap(16.).items_center()
        .child(row().size(64., 64.).radius(32.).center().fill(accent().alpha(0.16)).border(1., accent().alpha(0.6))
            .child(line("JA", 22., 650., accent())))
        .child(col().grow(1.).shrink().min_w(0.).gap(2.)
            .child(line(AUTHOR, 20., 650., text_primary()))
            .child(line(ROLE, 13., 500., text_primary()))
            .child(line(PLACE, 12., 400., text_muted())));
    let mut links = col().w_full().gap(8.);
    for (key, label, shown, url) in LINKS {
        links = links.child(link_row(key, label, shown, url));
    }
    let license = row().child(btn("Open-source license").variant(ButtonVariant::GhostMuted)
        .on_press(|s: &mut CompanionState| s.toast = open_notices().err().map(|e| format!("{e:#}")))
        .build(&zinc_kit()).key("open-notices"));
    page("About", concat!("Zdive ", env!("CARGO_PKG_VERSION")))
        .child(section_card("Author of this edition", author))
        .child(section_card("Contact", links))
        .child(license)
        .child(field_label(s.toast.as_deref().unwrap_or("")))
}

fn choice(key: String, name: &str, on: bool, order: usize, pick: impl Fn(&mut CompanionState) + 'static) -> El {
    shell::rise(row().key(key).h(46.).px(18.).gap(10.).items_center().radius(23.)
        .fill(if on { accent() } else { bg_elevated() }).hover_scale(1.04).press_scale(0.95)
        .on_press(move |s: &mut CompanionState| pick(s))
        .child(text(name).font(TextStyle::new(14., 600.).lh(21.)).color(if on { on_accent() } else { text_primary() })), order)
}

pub(super) fn language(s: &CompanionState, k: &Kit) -> El {
    let shown = crate::i18n::code();
    let mut ui = row().w_full().flex_wrap().gap(10.);
    for (i, (code, name)) in s.languages.iter().enumerate() {
        let pick = code.clone();
        ui = ui.child(choice(format!("ui-{code}"), name, *code == shown, i, move |s| s.set_ui_language(&pick)));
    }
    let cfg = &s.cfg_snapshot.voice;
    let light = cfg.engine == SpeechEngineKind::Light;
    let mut mine = row().w_full().flex_wrap().gap(10.);
    if cfg.languages.len() > 1 {
        mine = mine.child(choice("speech-auto".into(), &tr("Detect automatically"), light && cfg.language == "auto", 0, |s| s.choose_voice("auto")));
    }
    let known = |code: &str| tiny::LANGUAGES.iter().find(|l| l.code == code);
    for (i, language) in cfg.languages.iter().filter_map(|c| known(c)).enumerate() {
        let code = language.code;
        mine = mine.child(row().gap(2.).items_center()
            .child(choice(format!("speech-{code}"), language.name, light && cfg.language == code, i + 1, move |s| s.choose_voice(code)))
            .child(btn("Remove").variant(ButtonVariant::GhostMuted).control_size(ControlSize::Small)
                .on_press(move |s: &mut CompanionState| s.remove_voice(code)).build(k).key(format!("remove-{code}"))));
    }
    let mut voice = col().w_full().gap(14.);
    if !cfg.languages.is_empty() { voice = voice.child(mine); }
    if let Some(p) = s.installing { voice = voice.child(download_bar(p)); }
    let left: Vec<_> = tiny::LANGUAGES.iter().filter(|l| !cfg.languages.iter().any(|c| c == l.code)).collect();
    let shown_now = if s.all_voices { left.len() } else { 14 };
    let mut more = row().w_full().flex_wrap().gap(8.);
    for language in left.iter().take(shown_now) {
        let code = language.code;
        more = more.child(row().key(format!("add-{code}")).px(14.).py(8.).radius(17.).fill(bg_elevated()).border(1., border_subtle())
            .hover(bg_hover()).press_scale(0.96).opacity(if s.installing.is_some() { 0.5 } else { 1. })
            .on_press(move |s: &mut CompanionState| s.choose_voice(code))
            .child(rune::text(format!("+  {}", language.name)).font(TextStyle::new(12.5, 560.).lh(18.)).color(text_primary())));
    }
    voice = voice.child(line("Add a language (30 to 40 MB each). Speech stays on this PC.", 12.5, 400., text_muted()).wrap()).child(more)
        .child(row().child(btn(if s.all_voices { "Show fewer" } else { "Show all 75 languages" }).variant(ButtonVariant::GhostMuted)
            .on_press(|s: &mut CompanionState| s.all_voices = !s.all_voices).build(k).key("all-voices")))
        .child(line("English tasks start while you speak. Other languages start when you finish the sentence.", 12.5, 400., text_muted()).wrap());
    if let Some(error) = &s.setup_error { voice = voice.child(rune::text(error.clone()).wrap().color(danger())); }
    let own = col().w_full().gap(12.)
        .child(line("Create the template, translate the lines, save it with your language code as the file name, then press Reload.", 12.5, 400., text_muted()).wrap())
        .child(row().gap(10.)
            .child(btn("Create template").on_press(|s: &mut CompanionState| {
                let made = crate::i18n::write_template().and_then(|_| zdive_cursor::AppCatalog::open_path(&crate::i18n::folder().to_string_lossy()));
                s.toast = made.err().map(|e| format!("{e:#}"));
            }).build(k).key("lang-template"))
            .child(btn("Reload").variant(ButtonVariant::GhostMuted).on_press(|s: &mut CompanionState| {
                s.languages = crate::i18n::available();
                let code = s.cfg_snapshot.ui_language.clone();
                crate::i18n::set(&code);
            }).build(k).key("lang-reload")));
    col().w_full().gap(16.)
        .child(section_card("App language", ui))
        .child(section_card("Voice language", voice))
        .child(section_card("Add another language", own))
}

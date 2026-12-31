//! Window frame: the rail, the home stage, the live thread and the history grid.
use super::*;
use rune_kit::Kit;

static ICON_HOME: Icon = Icon { name: "zdive-home", view: 16.0,
    body: r#"<path d="M2.6 7.4L8 2.8L13.4 7.4V12.4A1 1 0 0 1 12.4 13.4H3.6A1 1 0 0 1 2.6 12.4Z" stroke="currentColor" stroke-width="1.35" stroke-linejoin="round" fill="none"/><path d="M6.4 13.2V9.6H9.6V13.2" stroke="currentColor" stroke-width="1.35" stroke-linejoin="round" fill="none"/>"# };
static ICON_HISTORY: Icon = Icon { name: "zdive-history", view: 16.0,
    body: r#"<path d="M2.8 8A5.2 5.2 0 1 0 4.5 4.1M2.6 2.6V5H5" stroke="currentColor" stroke-width="1.35" stroke-linecap="round" stroke-linejoin="round" fill="none"/><path d="M8 5.2V8.2L10 9.6" stroke="currentColor" stroke-width="1.35" stroke-linecap="round" stroke-linejoin="round" fill="none"/>"# };
static ICON_GEAR: Icon = Icon { name: "zdive-gear", view: 16.0,
    body: r#"<path d="M2.5 4.8H8M11.5 4.8H13.5M2.5 11.2H4.5M8 11.2H13.5" stroke="currentColor" stroke-width="1.35" stroke-linecap="round"/><circle cx="9.7" cy="4.8" r="1.8" stroke="currentColor" stroke-width="1.35" fill="none"/><circle cx="6.3" cy="11.2" r="1.8" stroke="currentColor" stroke-width="1.35" fill="none"/>"# };
static ICON_ARROW: Icon = Icon { name: "zdive-arrow", view: 16.0,
    body: r#"<path d="M8 13V3.4M3.9 7.4L8 3.2L12.1 7.4" stroke="currentColor" stroke-width="1.7" stroke-linecap="round" stroke-linejoin="round" fill="none"/>"# };
static ICON_CHECK: Icon = Icon { name: "zdive-check", view: 16.0,
    body: r#"<path d="M3.6 8.4L6.7 11.4L12.4 4.9" stroke="currentColor" stroke-width="1.7" stroke-linecap="round" stroke-linejoin="round" fill="none"/>"# };
static ICON_SPARK: Icon = Icon { name: "zdive-spark", view: 16.0,
    body: r#"<path d="M8 2.4L9.4 6.6L13.6 8L9.4 9.4L8 13.6L6.6 9.4L2.4 8L6.6 6.6Z" stroke="currentColor" stroke-width="1.3" stroke-linejoin="round" fill="none"/>"# };
static ICON_BOLT: Icon = Icon { name: "zdive-bolt", view: 16.0,
    body: r#"<path d="M8.8 2.4L3.8 9H7.6L7.2 13.6L12.2 7H8.4Z" stroke="currentColor" stroke-width="1.3" stroke-linejoin="round" fill="none"/>"# };
static ICON_ALERT: Icon = Icon { name: "zdive-alert", view: 16.0,
    body: r#"<path d="M8 4V8.8M8 11.6V11.7" stroke="currentColor" stroke-width="1.8" stroke-linecap="round"/>"# };

pub(super) const SAMPLES: [&str; 4] = ["Open YouTube and find a Rust tutorial",
    "Open Calculator and compute 57 * 8", "What is on my screen?", "Open Notepad and write a shopping list"];

/// Rise into place. `order` staggers neighbours.
pub(super) fn rise(e: El, order: usize) -> El {
    e.transition(Transition::offset(0., 18.).combined(Transition::opacity()))
        .enter_delay(0.035 * order.min(10) as f32)
}

pub(super) fn rail(s: &CompanionState) -> El {
    const ITEM: f32 = 58.;
    let items: [(&str, &'static Icon, ActiveTab, &'static str); 5] = [
        ("Home", &ICON_HOME, ActiveTab::Timeline, "nav-timeline"),
        ("History", &ICON_HISTORY, ActiveTab::History, "nav-history"),
        ("Settings", &ICON_GEAR, ActiveTab::Models, "nav-models"),
        ("Guide", &ICON_GUIDE, ActiveTab::Guide, "nav-guide"),
        ("About", &ICON_ABOUT, ActiveTab::About, "nav-about"),
    ];
    let at = items.iter().position(|i| i.2 == s.tab).unwrap_or(0);
    // One highlight glides between the items.
    let mut nav = col().w(72.)
        .child(el().key("nav-glider").absolute(6., 0.).size(60., ITEM - 6.).radius(18.)
            .fill(accent()).offset(0., ITEM * at as f32).motion(rune::Spring::new(0.34, 0.22)));
    for (i, (label, ic, tab, key)) in items.into_iter().enumerate() {
        let on = i == at;
        let ink = if on { on_accent() } else { text_muted() };
        nav = nav.child(col().key(key).size(72., ITEM - 6.).mb(6.).center().gap(3.)
            .role("button").label(label).hover_scale(1.06).press_scale(0.93)
            .on_press(move |s: &mut CompanionState| s.tab = tab)
            .child(icon(ic, 17.).color(ink))
            .child(text(label).font(inter_style(9.5, if on { 650. } else { 500. }).lh(12.)).color(ink)));
    }
    let update = crate::updates::ready().then(|| Button::new(tr("Update"))
        .variant(ButtonVariant::Contrast).control_size(ControlSize::Small)
        .on_press(|s: &mut CompanionState| { s.tab = ActiveTab::Models; s.settings_page = 4; })
        .build(&zinc_kit()).key("show-updates"));
    let mut bar = col().w(88.).h_full().py(14.).items_center()
        .child(el().size(46., 46.).child(logo(46.)).hover_scale(1.08)).child(el().h(20.)).child(nav).child(el().grow(1.));
    if let Some(update) = update { bar = bar.child(update).child(el().h(10.)); }
    bar.child(col().key("nav-language").size(48., 40.).center().radius(14.).fill(bg_elevated()).hover(bg_hover())
        .press_scale(0.93).role("button").label("Language")
        .on_press(|s: &mut CompanionState| { s.tab = ActiveTab::Models; s.settings_page = 5; })
        .child(rune::text(crate::i18n::code().to_uppercase()).font(inter_style(11.5, 700.).lh(14.)).color(accent())))
}

/// The voice orb. It breathes when idle, sends out rings while listening and spins while working.
fn orb(s: &CompanionState) -> El {
    let (listening, working) = (s.voice_ui.listening, s.live_status.running);
    let ink = if listening { warm() } else { accent() };
    let size = 236.;
    let layer = |d: f32| el().absolute((size - d) / 2., (size - d) / 2.).size(d, d).radius(d / 2.);
    let mut stage = el().key("orb").size(size, size).role("button").label("Toggle voice")
        .hover_scale(1.03).press_scale(0.95).on_press(|s: &mut CompanionState| s.toggle_voice())
        .child(layer(size).radial_gradient([0.5, 0.5], size / 2., [(0., ink.alpha(0.30)), (1., ink.alpha(0.))])
            .looping(rune::LoopSpec::scale(3.4, 0., 0.90, 1.06)));
    if listening {
        for i in 0..3 {
            stage = stage.child(layer(size).border(2.5, ink.alpha(0.55))
                .looping(rune::LoopSpec::scale(1.9, 0.62 * i as f64, 0.52, 1.0)));
        }
    }
    let turn = if working { 1.3 } else if listening { 3.2 } else { 9. };
    stage
        .child(layer(166.).conic_gradient([0.5, 0.5], 0., [(0., ink), (0.32, ink.alpha(0.12)),
            (0.55, warm().alpha(if listening { 0.9 } else { 0.55 })), (0.8, ink.alpha(0.10)), (1., ink)])
            .looping(rune::LoopSpec::conic_angle(turn)))
        .child(layer(150.).fill(bg_void()))
        .child(layer(128.).linear_gradient(2.4, [(0., ink), (1., if listening { Color::srgb(0xF29A3F) } else { Color::srgb(0x0E9F8E) })])
            .center()
            .child(icon(if working { &ICON_BOLT } else { &ICON_MIC }, 46.).color(on_accent())))
}

pub(super) fn home(s: &CompanionState, k: &Kit) -> El {
    let title = if s.live_status.running { "Working on it" } else if s.voice_ui.listening { "I'm listening" } else { "What should I do for you?" };
    let hint = trf(if s.voice_ui.listening { "Press {} to stop listening." } else { "Tap the circle, press {} or type below." },
        &s.cfg_snapshot.hotkeys.toggle_notch);
    let mut chips = row().flex_wrap().justify_center().gap(8.).max_w(720.);
    for (i, sample) in SAMPLES.into_iter().enumerate() {
        chips = chips.child(rise(row().key(format!("chip-{i}")).px(14.).py(8.).radius(17.).fill(bg_surface())
            .border(1., border_subtle()).hover(bg_hover()).hover_scale(1.03).press_scale(0.96)
            .on_press(move |s: &mut CompanionState| s.goal_edit = TextEdit::new(sample))
            .child(text(sample).font(inter_style(12., 500.).lh(16.)).color(text_muted())), 4 + i));
    }
    let mut saved = row().flex_wrap().justify_center().gap(8.).max_w(760.);
    for (i, task) in s.cfg_snapshot.saved_tasks.iter().enumerate() {
        let (run, drop) = (task.clone(), task.clone());
        saved = saved.child(rise(row().key(format!("saved-{i}")).gap(8.).px(14.).py(8.).radius(17.).items_center()
            .fill(accent().alpha(0.12)).border(1., accent().alpha(0.35))
            .child(row().gap(8.).items_center().hover_scale(1.03).press_scale(0.96)
                .on_press(move |s: &mut CompanionState| s.run_task(&run))
                .child(icon(&ICON_BOLT, 12.).color(accent()))
                .child(rune::text(truncate(task, 46)).font(inter_style(12.5, 600.).lh(16.)).color(text_primary())))
            .child(row().size(18., 18.).radius(9.).center().role("button").label("Remove").hover(bg_hover())
                .on_press(move |s: &mut CompanionState| s.toggle_saved(&drop))
                .child(rune::text("×").font(inter_style(13., 600.).lh(16.)).color(text_muted()))), 4 + i));
    }
    let mut below = col().items_center().gap(10.);
    if !s.cfg_snapshot.saved_tasks.is_empty() { below = below.child(saved); }
    let below = below.child(chips);
    col().key("home").w_full().grow(1.).shrink().min_h(0.).center().px(28.)
        .child(rise(orb(s), 0))
        .child(rise(text(title).font(big_style(34., 700.).lh(44.)).color(text_primary()), 1).mt(8.))
        .child(rise(rune::text(hint).font(inter_style(13.5, 450.).lh(20.)).color(text_muted()), 2).mt(4.))
        .child(rise(build_top_composer(s, k).max_w(760.), 3).mt(10.))
        .child(below)
}

pub(super) fn composer_button(ic: &'static Icon, label: &'static str, key: &'static str, fill: Color, ink: Color,
    run: impl Fn(&mut CompanionState) + 'static) -> El {
    row().key(key).size(44., 44.).radius(22.).center().fill(fill).role("button").label(label)
        .hover_scale(1.07).press_scale(0.9).on_press(move |s: &mut CompanionState| run(s))
        .child(icon(ic, 18.).color(ink))
}

pub(super) fn send_button(running: bool) -> El {
    if running {
        composer_button(&ICON_STOP, "Stop", "btn-stop", danger(), Color::srgb(0x2A0A05), |s| s.stop_active())
    } else {
        composer_button(&ICON_ARROW, "Run", "btn-run", accent(), on_accent(), |s| s.submit_goal())
    }
}

/// One line of the live thread: a marker on the rail and its card.
pub(super) fn step(id: &str, order: usize, last: bool, kind: &'static str, body: &str, ms: Option<u64>) -> El {
    let (ic, ink, fill): (&'static Icon, Color, Color) = match kind {
        "You" | "Update" => (&ICON_MIC, warm(), warm().alpha(0.13)),
        "Thinking" => (&ICON_SPARK, text_muted(), bg_surface()),
        "Done" => (&ICON_CHECK, accent(), accent().alpha(0.14)),
        "Error" | "Stopped" => (&ICON_ALERT, danger(), danger().alpha(0.13)),
        _ => (&ICON_BOLT, accent(), bg_surface()),
    };
    let mut mark = col().w(34.).items_center().self_stretch()
        .child(row().size(34., 34.).radius(17.).center().fill(ink.alpha(0.17)).child(icon(ic, 15.).color(ink)));
    if !last { mark = mark.child(el().w(2.).grow(1.).my(4.).radius(1.).fill(border_strong())); }
    let mut head = row().w_full().justify_between().items_center()
        .child(text(kind).font(inter_style(11.5, 650.).lh(15.)).color(ink));
    if let Some(ms) = ms {
        let took = if ms < 1000 { format!("{ms} ms") } else { format!("{:.1} s", ms as f64 / 1000.) };
        head = head.child(rune::text(took).font(inter_style(11., 500.).lh(15.)).color(text_dim()));
    }
    rise(row().key(format!("step-{id}")).w_full().gap(14.)
        .child(mark)
        .child(col().grow(1.).shrink().min_w(0.).mb(12.).px(18.).py(13.).gap(4.).radius(18.).fill(fill)
            .child(head)
            .child(rune::text(body.to_owned()).wrap().font(inter_style(14.5, 470.).lh(21.)).color(text_primary()))), order)
}

pub(super) fn history(s: &CompanionState, k: &Kit) -> El {
    let mut grid = row().w_full().flex_wrap().gap(14.);
    let earlier = s.past_runs.iter().filter(|p| !s.runs.iter().any(|r| r.run_id == p.run_id));
    let runs: Vec<_> = s.runs.iter().rev().chain(earlier.rev()).take(60).collect();
    for (i, run) in runs.iter().enumerate() {
        let id = run.run_id.clone();
        let (state, ink) = match run.success { Some(true) => ("Completed", accent()), Some(false) => ("Stopped", danger()), None => ("Running", warm()) };
        grid = grid.child(rise(col().key(format!("run-{}", run.run_id)).w(320.).h(132.).px(18.).py(18.).radius(22.).fill(bg_surface())
            .border(1., border_subtle()).hover(bg_elevated()).hover_scale(1.02).press_scale(0.97).justify_between()
            .on_press(move |s: &mut CompanionState| { s.selected_run_id = Some(id.clone()); s.home = false; s.tab = ActiveTab::Timeline; })
            .child(rune::text(truncate(&run.goal, 64)).wrap().font(inter_style(15., 620.).lh(21.)).color(text_primary()))
            .child(row().w_full().gap(8.).items_center()
                .child(el().size(8., 8.).radius(4.).fill(ink))
                .child(text(state).font(inter_style(11.5, 600.).lh(15.)).color(ink))
                .child(el().grow(1.))
                .child(rune::text(format!("{}  ·  {:.1} s", when(run), run.total_ms.unwrap_or(0) as f64 / 1000.)).font(inter_style(11.5, 500.).lh(15.)).color(text_dim()))), i));
    }
    let body = if runs.is_empty() {
        col().w_full().h(260.).center().gap(6.)
            .child(text("Nothing here yet").font(inter_style(17., 620.).lh(24.)).color(text_primary()))
            .child(text("Your finished tasks will appear here.").font(inter_style(13., 450.).lh(19.)).color(text_muted()))
    } else { grid };
    let keep = s.cfg_snapshot.keep_history;
    let tools = row().w_full().gap(10.).items_center()
        .child(btn(if keep { "Keep history: on" } else { "Keep history: off" })
            .on_press(|s: &mut CompanionState| {
                s.cfg_snapshot.keep_history = !s.cfg_snapshot.keep_history;
                s.commit_config(true);
            }).build(k).key("keep-history"))
        .child(btn("Clear earlier tasks").variant(ButtonVariant::GhostMuted).disabled(s.past_runs.is_empty())
            .on_press(|s: &mut CompanionState| s.clear_history()).build(k).key("clear-history"))
        .child(text("Saved only on this PC.").font(inter_style(12., 430.).lh(17.)).color(text_dim()));
    pages::page("History", "Your tasks. Click one to see its steps.").child(tools).child(body)
}

/// Local time for today's tasks, the date for older ones.
fn when(run: &RunTrace) -> String {
    let at = run.started_at.with_timezone(&chrono::Local);
    let today = at.date_naive() == chrono::Local::now().date_naive();
    at.format(if today { "%H:%M" } else { "%d %b, %H:%M" }).to_string()
}

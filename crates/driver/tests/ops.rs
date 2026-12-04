use soundcheck_driver::device::Result;
use soundcheck_driver::{Device, Driver, DriverError, DriverKind, Element, Matcher, Rect, Stop};
use std::path::Path;
use std::sync::Mutex;

/// Serves screens in order (the last one stays) and records every input.
struct Fake {
    platform: DriverKind,
    screens: Mutex<Vec<Vec<Element>>>,
    actions: Mutex<Vec<String>>,
    /// What typing puts in the focused field; `None` drops it, like a lost keystroke.
    typed: Mutex<Vec<Option<String>>>,
    /// What another process shows over the app, and how many times it was read.
    others: Option<Vec<Element>>,
    others_reads: Mutex<u32>,
    /// How many times the app's screen was read.
    reads: Mutex<u32>,
    /// The elements a hit at their tap point shows as they were read.
    shown: Vec<Element>,
}

impl Fake {
    fn new(screens: Vec<Vec<Element>>) -> Self {
        Fake {
            platform: DriverKind::Android,
            screens: Mutex::new(screens),
            actions: Mutex::new(Vec::new()),
            typed: Mutex::new(Vec::new()),
            others: None,
            others_reads: Mutex::new(0),
            reads: Mutex::new(0),
            shown: Vec::new(),
        }
    }
    fn with_others(screens: Vec<Vec<Element>>, others: Vec<Element>) -> Self {
        Fake {
            others: Some(others),
            ..Fake::new(screens)
        }
    }
    fn log(&self, action: String) {
        self.actions.lock().unwrap().push(action);
    }
}

impl Device for Fake {
    fn driver(&self) -> DriverKind {
        self.platform
    }
    async fn read(&self, _all: bool) -> Result<Vec<Element>> {
        *self.reads.lock().unwrap() += 1;
        let mut screens = self.screens.lock().unwrap();
        Ok(if screens.len() > 1 {
            screens.remove(0)
        } else {
            screens[0].clone()
        })
    }
    async fn read_others(&self) -> Result<Vec<Element>> {
        *self.others_reads.lock().unwrap() += 1;
        Ok(self.others.clone().unwrap_or_default())
    }
    async fn shows(&self, element: &Element) -> Result<bool> {
        Ok(self.shown.contains(element))
    }
    async fn tap_at(&self, x: f64, y: f64) -> Result<()> {
        self.log(format!("tap {x},{y}"));
        Ok(())
    }
    async fn hold_at(&self, x: f64, y: f64, ms: u64) -> Result<()> {
        self.log(format!("hold {x},{y} {ms}"));
        Ok(())
    }
    async fn touch(&self, stops: &[Stop], keep: bool) -> Result<()> {
        let path: Vec<String> = stops
            .iter()
            .map(|s| format!("{},{}+{}", s.x, s.y, s.pause_ms))
            .collect();
        self.log(format!("touch {} keep={keep}", path.join(" ")));
        Ok(())
    }
    async fn release(&self, back: bool) -> Result<()> {
        self.log(format!("release back={back}"));
        Ok(())
    }
    async fn swipe(&self, from: (f64, f64), to: (f64, f64), ms: u64) -> Result<()> {
        self.log(format!("swipe {from:?} {to:?} {ms}"));
        Ok(())
    }
    async fn type_text(&self, text: &str) -> Result<()> {
        self.log(format!("type {text}"));
        let landed = self
            .typed
            .lock()
            .unwrap()
            .pop()
            .unwrap_or(Some(text.into()));
        let mut screens = self.screens.lock().unwrap();
        let screen = screens.last_mut().unwrap();
        if let Some(field) = screen
            .iter_mut()
            .find(|e| e.role.as_deref() == Some("field"))
        {
            field.value = landed;
        }
        Ok(())
    }
    async fn clear(&self, chars: usize) -> Result<()> {
        self.log(format!("clear {chars}"));
        Ok(())
    }
    async fn launch(&self) -> Result<()> {
        self.log("launch".into());
        Ok(())
    }
    async fn screenshot(&self, _path: &Path) -> Result<()> {
        Ok(())
    }
    async fn errors(&self) -> Result<Vec<String>> {
        Ok(vec![])
    }
}

fn el(label: &str, x: f64) -> Element {
    Element {
        label: label.into(),
        frame: Rect {
            x,
            y: 0.0,
            width: 10.0,
            height: 10.0,
        },
        enabled: true,
        ..Element::default()
    }
}

fn m(target: &str) -> Matcher {
    Matcher::parse(target).unwrap()
}

#[tokio::test(start_paused = true)]
async fn tap_at_a_point_taps_it_without_reading_the_screen() {
    let driver = Driver::new(Fake::new(vec![]));
    let tapped = driver.tap(&m("at:90,69"), false).await.unwrap();
    assert_eq!(tapped.label, "at:90,69");
    assert_eq!(*driver.device.actions.lock().unwrap(), ["tap 90,69"]);
}

#[test]
fn a_point_needs_two_numbers() {
    assert!(Matcher::parse("at:90").is_err());
    assert!(Matcher::parse("at:x,69").is_err());
    assert!(Matcher::parse("at: 90, 69.5").is_ok());
}

#[tokio::test(start_paused = true)]
async fn tap_scrolls_an_element_out_of_view_into_it_first() {
    let area = Rect {
        x: 0.0,
        y: 0.0,
        width: 100.0,
        height: 50.0,
    };
    let off = Element {
        scroll: Some(area),
        ..el("Crotchet", 150.0)
    };
    // Still gliding on the first read after the swipe, then still.
    let driver = Driver::new(Fake::new(vec![
        vec![off],
        vec![el("Crotchet", 40.0)],
        vec![el("Crotchet", 20.0)],
    ]));
    let tapped = driver.tap(&m("Crotchet"), false).await.unwrap();
    assert_eq!(tapped.frame.x, 20.0);
    assert_eq!(
        *driver.device.actions.lock().unwrap(),
        ["swipe (80.0, 25.0) (20.0, 25.0) 300", "tap 25,5"]
    );
}

#[tokio::test(start_paused = true)]
async fn tap_waits_for_the_element_then_taps_its_centre() {
    let driver = Driver::new(Fake::new(vec![vec![], vec![], vec![el("Save", 100.0)]]));
    let tapped = driver.tap(&m("Save"), false).await.unwrap();
    assert_eq!(tapped.label, "Save");
    assert_eq!(*driver.device.actions.lock().unwrap(), ["tap 105,5"]);
}

#[tokio::test(start_paused = true)]
async fn last_takes_the_last_match() {
    let driver = Driver::new(Fake::new(vec![vec![
        el("Revoke", 0.0),
        el("Revoke", 200.0),
    ]]));
    driver.tap(&m("Revoke"), true).await.unwrap();
    assert_eq!(*driver.device.actions.lock().unwrap(), ["tap 205,5"]);
}

#[tokio::test(start_paused = true)]
async fn a_missing_element_times_out_without_tapping() {
    let driver = Driver::new(Fake::new(vec![vec![el("Cancel", 0.0)]]));
    let err = driver.tap(&m("Save"), false).await.unwrap_err();
    assert!(matches!(err, DriverError::NotFound(_)));
    assert!(driver.device.actions.lock().unwrap().is_empty());
}

#[tokio::test(start_paused = true)]
async fn check_reads_once_for_every_assertion() {
    let driver = Driver::new(Fake::new(vec![
        vec![el("Undo", 0.0)],
        vec![el("Redo", 0.0)],
    ]));
    let lines = driver
        .check(&["Undo".into(), "!Redo".into(), "Redo".into()])
        .await
        .unwrap();
    let oks: Vec<bool> = lines.iter().map(|l| l.ok).collect();
    assert_eq!(
        oks,
        [true, true, false],
        "all three judged on the first screen"
    );
}

#[tokio::test(start_paused = true)]
async fn expect_with_a_timeout_waits_for_late_ui() {
    let late = || Fake::new(vec![vec![], vec![], vec![el("Saved", 0.0)]]);
    assert!(
        Driver::new(late())
            .expect_within(&m("Saved"), 0)
            .await
            .is_err()
    );
    let found = Driver::new(late())
        .expect_within(&m("Saved"), 2_000)
        .await
        .unwrap();
    assert_eq!(found.label, "Saved");
    assert!(
        Driver::new(late())
            .expect_within(&m("Saved"), 999_999)
            .await
            .is_err(),
        "timeouts are capped"
    );
}

#[tokio::test(start_paused = true)]
async fn a_target_only_another_process_shows_is_tapped() {
    let app = vec![el("Sign in with Google", 0.0)];
    let driver = Driver::new(Fake::with_others(vec![app], vec![el("Continue", 50.0)]));
    driver.tap(&m("Continue"), false).await.unwrap();
    assert_eq!(*driver.device.actions.lock().unwrap(), ["tap 55,5"]);
    assert_eq!(*driver.device.others_reads.lock().unwrap(), 1);
}

#[tokio::test(start_paused = true)]
async fn a_target_on_the_apps_screen_never_looks_at_other_processes() {
    let app = vec![el("Saved", 0.0)];
    let driver = Driver::new(Fake::with_others(vec![app], vec![el("Continue", 50.0)]));
    driver.tap(&m("Saved"), false).await.unwrap();
    driver.expect(&m("Saved")).await.unwrap();
    assert_eq!(*driver.device.others_reads.lock().unwrap(), 0);
}

#[tokio::test(start_paused = true)]
async fn a_target_slow_to_appear_looks_at_other_processes_every_three_seconds() {
    let mut late = vec![vec![]; 20];
    late.push(vec![el("Saved", 0.0)]);
    let driver = Driver::new(Fake::with_others(late, vec![el("Continue", 50.0)]));
    let start = tokio::time::Instant::now();
    driver.tap(&m("Saved"), false).await.unwrap();
    let looks = start.elapsed().as_millis() / 3_000 + 1;
    assert_eq!(
        u128::from(*driver.device.others_reads.lock().unwrap()),
        looks
    );
}

#[tokio::test(start_paused = true)]
async fn see_and_the_settled_screen_show_what_another_process_draws_over_the_app() {
    let app = vec![el("Add PDFs", 0.0)];
    let driver = Driver::new(Fake::with_others(vec![app], vec![el("import-canon", 50.0)]));
    let labels = |elements: Vec<Element>| elements.into_iter().map(|e| e.label).collect::<Vec<_>>();
    assert_eq!(
        labels(driver.see(None, false).await.unwrap()),
        ["Add PDFs", "import-canon"]
    );
    assert_eq!(
        labels(driver.see(Some(&m("import-canon")), false).await.unwrap()),
        ["import-canon"]
    );
    assert_eq!(
        labels(driver.settled().await.unwrap()),
        ["Add PDFs", "import-canon"]
    );
    assert_eq!(*driver.device.others_reads.lock().unwrap(), 3);
}

#[tokio::test(start_paused = true)]
async fn absent_checks_ignore_other_processes() {
    let app = vec![el("Library", 0.0)];
    let driver = Driver::new(Fake::with_others(vec![app], vec![el("Continue", 50.0)]));
    driver.gone_within(&m("Continue"), 2_000).await.unwrap();
    let lines = driver.check(&["!Continue".into()]).await.unwrap();
    assert!(lines[0].ok);
    assert_eq!(*driver.device.others_reads.lock().unwrap(), 0);
}

#[tokio::test(start_paused = true)]
async fn gone_with_a_timeout_waits_for_it_to_leave() {
    let leaving = || Fake::new(vec![vec![el("Syncing", 0.0)], vec![]]);
    assert!(
        Driver::new(leaving())
            .gone_within(&m("Syncing"), 0)
            .await
            .is_err()
    );
    Driver::new(leaving())
        .gone_within(&m("Syncing"), 2_000)
        .await
        .unwrap();
    let stuck = Driver::new(Fake::new(vec![vec![el("Syncing", 0.0)]]));
    assert!(stuck.gone_within(&m("Syncing"), 2_000).await.is_err());
}

#[tokio::test(start_paused = true)]
async fn check_with_a_timeout_reads_until_all_hold() {
    let driver = Driver::new(Fake::new(vec![
        vec![el("Undo", 0.0)],
        vec![el("Undo", 0.0), el("Redo", 0.0)],
    ]));
    let lines = driver
        .check_within(&["Undo".into(), "Redo".into()], 2_000)
        .await
        .unwrap();
    assert!(lines.iter().all(|l| l.ok));
    let never = Driver::new(Fake::new(vec![vec![el("Undo", 0.0)]]));
    let lines = never
        .check_within(&["Undo".into(), "Redo".into()], 1_000)
        .await
        .unwrap();
    let oks: Vec<bool> = lines.iter().map(|l| l.ok).collect();
    assert_eq!(oks, [true, false], "the last read's, once time runs out");
}

#[tokio::test(start_paused = true)]
async fn gone_is_exact_by_default() {
    let driver = Driver::new(Fake::new(vec![vec![el("Shuffle Order…", 0.0)]]));
    driver.gone(&m("Shuffle Order")).await.unwrap();
    assert!(driver.gone(&m("prefix:Shuffle Order")).await.is_err());
}

#[tokio::test(start_paused = true)]
async fn type_says_when_keys_were_dropped() {
    let mut field = el("Search", 0.0);
    field.role = Some("field".into());
    field.value = Some(String::new());
    let driver = Driver::new(Fake::new(vec![vec![field]]));
    driver.device.typed.lock().unwrap().extend([
        Some("Bowling For Soup".into()),
        Some("Boling For Soup".into()),
    ]);
    let err = driver
        .type_checked("Bowling For Soup")
        .await
        .unwrap_err()
        .to_string();
    assert!(err.contains("Search shows \"Boling For Soup\""), "{err}");
    driver.type_checked("Bowling For Soup").await.unwrap();
}

#[tokio::test(start_paused = true)]
async fn fill_retries_when_typing_drops_characters() {
    let mut field = el("Title", 0.0);
    field.focused = true;
    field.role = Some("field".into());
    field.value = Some("Old title".into());
    let driver = Driver::new(Fake::new(vec![vec![field]]));
    // The first attempt loses keystrokes; the second lands.
    driver
        .device
        .typed
        .lock()
        .unwrap()
        .extend([Some("Opener".into()), Some("Opnr".into())]);
    driver.fill(&m("Title"), "Opener").await.unwrap();
    let actions = driver.device.actions.lock().unwrap();
    assert_eq!(actions.iter().filter(|a| a.starts_with("type")).count(), 2);
    assert!(
        actions.contains(&"clear 14".to_string()),
        "clears enough for the old value: {actions:?}"
    );
}

#[tokio::test(start_paused = true)]
async fn absurd_values_are_refused_before_touching_the_device() {
    let driver = Driver::new(Fake::new(vec![vec![el("Back", 0.0)]]));
    let err = driver
        .wait(&m("Back"), 60_000_000)
        .await
        .unwrap_err()
        .to_string();
    assert!(err.contains("wait takes milliseconds"), "{err}");
    assert!(driver.network_drop(0).await.is_err());
    assert!(driver.device.actions.lock().unwrap().is_empty());
}

#[tokio::test(start_paused = true)]
async fn double_tap_takes_a_point() {
    let driver = Driver::new(Fake::new(vec![]));
    driver.double_tap(&m("at:516,700"), false).await.unwrap();
    assert_eq!(
        *driver.device.actions.lock().unwrap(),
        ["tap 516,700", "tap 516,700"]
    );
}

#[tokio::test(start_paused = true)]
async fn a_touch_finds_every_stop_before_it_goes_down() {
    let thumb = el("Thumb", 100.0);
    let driver = Driver::new(Fake::new(vec![vec![thumb]]));
    let path = [(m("Thumb"), 300), (m("at:500,200"), 0), (m("Thumb"), 0)];
    driver.touch(&path, false).await.unwrap();
    assert_eq!(
        *driver.device.actions.lock().unwrap(),
        ["touch 105,5+300 500,200+0 105,5+0 keep=false"]
    );
    let err = driver.touch(&[(m("Gone"), 0)], false).await.unwrap_err();
    assert!(err.to_string().contains("Gone"), "{err}");
    assert_eq!(driver.device.actions.lock().unwrap().len(), 1);
}

#[tokio::test(start_paused = true)]
async fn a_touch_refuses_an_empty_path_and_long_rests() {
    let driver = Driver::new(Fake::new(vec![vec![]]));
    assert!(driver.touch(&[], false).await.is_err());
    assert!(driver.touch(&[(m("at:1,1"), 60_000)], false).await.is_err());
    assert!(driver.device.actions.lock().unwrap().is_empty());
}

#[tokio::test(start_paused = true)]
async fn a_platform_without_a_tool_refuses_it_clearly() {
    let driver = Driver::new(Fake::new(vec![vec![]]));
    let err = driver.network_drop(30).await.unwrap_err().to_string();
    assert_eq!(err, "network-drop isn't available on the android driver");
    let err = driver
        .device
        .goto("http://localhost")
        .await
        .unwrap_err()
        .to_string();
    assert_eq!(err, "goto isn't available on the android driver");
}

#[tokio::test(start_paused = true)]
async fn fill_waits_for_the_clear_to_land_before_typing() {
    let field = |value: &str| {
        let mut f = el("Title", 0.0);
        f.focused = true;
        f.role = Some("field".into());
        f.value = Some(value.into());
        vec![f]
    };
    // The deletes are still landing: the field empties over a few reads before it holds still.
    let driver = Driver::new(Fake::new(vec![
        field("Old title"),
        field("Old ti"),
        field("O"),
        field(""),
        field(""),
    ]));
    driver.fill(&m("Title"), "Opener").await.unwrap();
    let actions = driver.device.actions.lock().unwrap();
    assert_eq!(
        actions.iter().filter(|a| a.starts_with("type")).count(),
        1,
        "typed before the field held still, so it had to retry: {actions:?}"
    );
}

#[tokio::test(start_paused = true)]
async fn fill_clears_only_once_the_field_has_focus() {
    let field = |focused: bool| {
        let mut f = el("Title", 0.0);
        f.role = Some("field".into());
        f.value = Some(if focused { "" } else { "Old title" }.into());
        f.focused = focused;
        vec![f]
    };
    // Focus is still on another field for a few reads after the tap.
    let driver = Driver::new(Fake::new(vec![
        field(false),
        field(false),
        field(false),
        field(true),
    ]));
    driver.fill(&m("Title"), "Opener").await.unwrap();
    let actions = driver.device.actions.lock().unwrap();
    assert_eq!(
        actions.iter().filter(|a| a.starts_with("tap")).count(),
        1,
        "{actions:?}"
    );
    assert_eq!(
        actions.iter().filter(|a| a.starts_with("clear")).count(),
        1,
        "{actions:?}"
    );
}

#[tokio::test(start_paused = true)]
async fn fill_on_a_label_names_the_field_its_tap_focused_and_types_nothing() {
    let label = el("Title*", 0.0);
    let mut field = el("Title", 60.0);
    field.role = Some("field".into());
    let mut focused = field.clone();
    focused.focused = true;
    let driver = Driver::new(Fake::new(vec![
        vec![label.clone(), field],
        vec![label, focused],
    ]));

    let err = driver
        .fill(&m("Title*"), "Opener")
        .await
        .unwrap_err()
        .to_string();

    assert_eq!(
        err,
        "\"Title*\" isn't a field: tapping it focused \"Title\". Fill that instead"
    );
    let actions = driver.device.actions.lock().unwrap();
    assert_eq!(actions.len(), 1, "{actions:?}");
    assert!(actions[0].starts_with("tap"), "{actions:?}");
}

#[tokio::test(start_paused = true)]
async fn fill_doesnt_blame_a_field_that_already_had_focus() {
    let label = el("Title*", 0.0);
    let mut other = el("Artist", 60.0);
    other.role = Some("field".into());
    other.focused = true;
    other.value = Some("Pachelbel".into());
    let driver = Driver::new(Fake::new(vec![vec![label, other]]));

    let err = driver
        .fill(&m("Title*"), "Opener")
        .await
        .unwrap_err()
        .to_string();

    assert_eq!(err, "\"Title*\" never took focus after 3 taps");
    let actions = driver.device.actions.lock().unwrap();
    assert!(
        !actions
            .iter()
            .any(|a| a.starts_with("clear") || a.starts_with("type")),
        "{actions:?}"
    );
}

#[tokio::test(start_paused = true)]
async fn fill_never_clears_a_field_that_wont_take_focus() {
    let mut field = el("Title", 0.0);
    field.role = Some("field".into());
    let driver = Driver::new(Fake::new(vec![vec![field]]));
    let err = driver
        .fill(&m("Title"), "Opener")
        .await
        .unwrap_err()
        .to_string();
    assert_eq!(err, "\"Title\" never took focus after 3 taps");
    let actions = driver.device.actions.lock().unwrap();
    assert!(
        !actions.iter().any(|a| a.starts_with("clear")),
        "{actions:?}"
    );
}

#[tokio::test(start_paused = true)]
async fn fill_and_type_check_spaces_as_they_landed_and_see_shows_them() {
    for text in ["   ", "Hymns "] {
        let mut field = el("Collection name", 0.0);
        field.focused = true;
        field.role = Some("field".into());
        let driver = Driver::new(Fake::new(vec![vec![field]]));
        driver.fill(&m("Collection name"), text).await.unwrap();
        let seen = driver.see(None, false).await.unwrap();
        assert_eq!(seen[0].value.as_deref(), Some(text));
        assert_eq!(
            seen[0].line(),
            format!("Collection name = \"{text}\" (focused)")
        );

        driver.type_checked(text).await.unwrap();
        // The same text with its spaces lost is keys dropped, as a person would see.
        let lost = text.trim_end().to_string();
        driver.device.typed.lock().unwrap().push(Some(lost.clone()));
        let dropped = driver.type_checked(text).await;

        if lost.is_empty() {
            // Nothing readable changed, so there's nothing to check against.
            continue;
        }

        let err = dropped.unwrap_err().to_string();
        assert!(err.contains("Collection name shows \"Hymns\""), "{err}");
    }
}

fn reads(driver: &Driver<Fake>) -> u32 {
    std::mem::take(&mut *driver.device.reads.lock().unwrap())
}

#[tokio::test(start_paused = true)]
async fn a_tap_after_the_screen_settled_takes_its_target_from_it_when_a_hit_shows_it() {
    let driver = Driver::new(Fake {
        shown: vec![el("Save", 20.0)],
        ..Fake::new(vec![vec![el("Cancel", 0.0), el("Save", 20.0)]])
    });
    driver.settled().await.unwrap();
    reads(&driver);
    driver.tap(&m("Save"), false).await.unwrap();
    assert_eq!(reads(&driver), 0);
    assert_eq!(*driver.device.actions.lock().unwrap(), ["tap 25,5"]);
    // It serves once: the next tap, with no input settled since, reads.
    driver.tap(&m("Save"), false).await.unwrap();
    assert!(reads(&driver) > 0);
}

#[tokio::test(start_paused = true)]
async fn a_tap_reads_again_when_the_hit_shows_something_else() {
    let driver = Driver::new(Fake::new(vec![vec![el("Save", 20.0)]]));
    driver.see(None, false).await.unwrap();
    reads(&driver);
    driver.tap(&m("Save"), false).await.unwrap();
    assert!(reads(&driver) > 0);
}

#[tokio::test(start_paused = true)]
async fn a_button_a_hit_cant_show_is_touched_by_its_own_text_without_scanning_again() {
    let button = Element {
        frame: Rect {
            x: 0.0,
            y: 0.0,
            width: 100.0,
            height: 40.0,
        },
        ..el("Recents", 0.0)
    };
    let text = el("Recents", 30.0);
    let driver = Driver::new(Fake {
        shown: vec![text.clone()],
        ..Fake::with_others(vec![vec![el("Library", 200.0)]], vec![button, text])
    });
    driver.settled().await.unwrap();
    let scans = *driver.device.others_reads.lock().unwrap();
    driver.tap(&m("Recents"), false).await.unwrap();
    assert_eq!(*driver.device.others_reads.lock().unwrap(), scans);
    assert_eq!(*driver.device.actions.lock().unwrap(), ["tap 35,5"]);
}

#[tokio::test(start_paused = true)]
async fn the_kept_screen_looks_in_the_app_before_other_processes() {
    let driver = Driver::new(Fake {
        shown: vec![el("Continue", 0.0), el("Continue", 50.0)],
        ..Fake::with_others(vec![vec![el("Continue", 0.0)]], vec![el("Continue", 50.0)])
    });
    driver.settled().await.unwrap();
    driver.tap(&m("Continue"), true).await.unwrap();
    assert_eq!(*driver.device.actions.lock().unwrap(), ["tap 5,5"]);
}

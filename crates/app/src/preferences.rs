//! The app's preferences, read once at start and shared by every window:
//! Settings changes them, the generator remembers its options in them, the
//! menu bar item follows them. A change applies at once and is saved, one
//! save at a time; a save that fails puts them back, unless a newer change
//! is saved after it. Views observe [`Prefs`] to follow them.

use gpui::{App, AppContext as _, Context, Entity, EventEmitter, Global};
use rbw_desktop_core::{Error, Preferences};

use crate::backend;
use crate::clipboard;
use crate::icons::Icons;

type Change = Box<dyn Fn(&mut Preferences)>;
type Then = Box<dyn FnOnce(&mut App)>;

pub struct Prefs {
    preferences: Preferences,
    /// Whether they have been read; until then they are the defaults.
    loaded: bool,
    /// Changes made before they were read, made again on what was read.
    early: Vec<Change>,
    /// What waits for them to be read.
    waiting: Vec<Then>,
    /// The preferences as last read or saved: what a failed save puts back.
    saved: Preferences,
    /// Whether a save is on the way.
    saving: bool,
    /// Whether they changed while a save was on the way, to be saved once
    /// it ends.
    save_again: bool,
}

/// A change could not be saved; the preferences are back as they were.
pub struct SaveFailed(pub Error);

impl EventEmitter<SaveFailed> for Prefs {}

struct Shared(Entity<Prefs>);

impl Global for Shared {}

/// Reads the preferences. Call once the backend is set up.
pub fn init(cx: &mut App) {
    let prefs = cx.new(|cx| {
        backend::request(
            cx,
            |backend| backend.preferences(),
            |this: &mut Prefs, result, cx| {
                this.loaded = true;
                match result {
                    Ok(read) => {
                        let early = std::mem::take(&mut this.early);
                        this.preferences = read.clone();
                        for change in &early {
                            change(&mut this.preferences);
                        }
                        let changed = this.preferences != read;
                        this.saved = read;
                        if changed {
                            this.save(cx);
                        }
                    }
                    Err(error) => log::warn!("reading the preferences: {error}"),
                }
                apply(&this.preferences, cx);
                cx.notify();
                for then in std::mem::take(&mut this.waiting) {
                    cx.defer(then);
                }
            },
        )
        .detach();
        Prefs {
            preferences: Preferences::default(),
            loaded: false,
            early: vec![],
            waiting: vec![],
            saved: Preferences::default(),
            saving: false,
            save_again: false,
        }
    });
    cx.set_global(Shared(prefs));
}

impl Prefs {
    pub fn global(cx: &App) -> Entity<Self> {
        cx.global::<Shared>().0.clone()
    }

    pub fn try_global(cx: &App) -> Option<Entity<Self>> {
        cx.try_global::<Shared>().map(|shared| shared.0.clone())
    }

    pub fn get(&self) -> &Preferences {
        &self.preferences
    }

    pub fn loaded(&self) -> bool {
        self.loaded
    }

    /// Changes the preferences now and saves them. A change made before
    /// they were read is saved on top of what was read, so that it never
    /// writes the defaults over the others.
    pub fn update(&mut self, change: impl Fn(&mut Preferences) + 'static, cx: &mut Context<Self>) {
        let before = self.preferences.clone();
        change(&mut self.preferences);
        if self.preferences == before {
            return;
        }
        apply(&self.preferences, cx);
        cx.notify();
        if self.loaded {
            self.save(cx);
        } else {
            self.early.push(Box::new(change));
        }
    }

    /// Saves the preferences, after the save on the way if there is one,
    /// so that an older save never lands after a newer one. A save that
    /// fails puts back the preferences saved before, unless they changed
    /// again since: the newer ones, which hold the change too, are saved
    /// next.
    fn save(&mut self, cx: &mut Context<Self>) {
        if self.saving {
            self.save_again = true;
            return;
        }
        self.saving = true;
        let saving = self.preferences.clone();
        let sent = saving.clone();
        backend::request(
            cx,
            move |backend| backend.set_preferences(&sent),
            move |this, result, cx| {
                this.saving = false;
                let again = std::mem::take(&mut this.save_again);
                match result {
                    Ok(()) => this.saved = saving,
                    Err(error) => {
                        log::warn!("saving the preferences: {error}");
                        if !again && this.preferences == saving {
                            let before = this.saved.clone();
                            apply(&before, cx);
                            this.preferences = before;
                            cx.emit(SaveFailed(error));
                            cx.notify();
                        }
                    }
                }
                if again && this.preferences != this.saved {
                    this.save(cx);
                }
            },
        )
        .detach();
    }
}

/// Runs `then` once the preferences have been read, at once if they have,
/// such as opening the main window where it was last.
pub fn when_read(cx: &mut App, then: impl FnOnce(&mut App) + 'static) {
    let prefs = Prefs::global(cx);
    if prefs.read(cx).loaded {
        then(cx);
    } else {
        prefs.update(cx, |prefs, _| prefs.waiting.push(Box::new(then)));
    }
}

/// Reads or changes [`Prefs`] without registering a test harness dependency on it.
pub fn try_global(cx: &App) -> Option<Entity<Prefs>> {
    Prefs::try_global(cx)
}

/// [`Prefs::update`] from anywhere.
pub fn update(cx: &mut App, change: impl Fn(&mut Preferences) + 'static) {
    Prefs::global(cx).update(cx, |prefs, cx| prefs.update(change, cx));
}

/// Makes the rest of the app follow the preferences.
fn apply(preferences: &Preferences, cx: &mut App) {
    clipboard::set_clear_after(preferences.clipboard_clear, cx);
    let website_icons = preferences.website_icons;
    Icons::global(cx).update(cx, |icons, cx| icons.set_enabled(website_icons, cx));
}

//! The thread that reads the pixels of the browser's windows and puts them together.

use std::collections::HashMap;
use std::collections::hash_map::Entry;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::sync::mpsc::sync_channel;
use std::thread;
use std::time::Duration;

use super::{Shared, Shown, lock, win};
use crate::layers::{self, Layer};
use crate::{Error, Frame, Result};

/// The longest the thread sleeps without news: a window that closed gives none.
const PAUSE: Duration = Duration::from_millis(250);

/// A window that is read, and what was seen of it last.
struct Film {
    reel: win::Reel,
    layer: Option<Layer>,
}

/// Starts the thread; it ends with the display.
///
/// # Errors
/// Windows has no capture.
pub(super) fn start(shared: &Arc<Shared>) -> Result<()> {
    let shared = Arc::clone(shared);
    let (ready, is_ready) = sync_channel(1);
    thread::Builder::new().name("spidair-eyes".into()).spawn(move || {
        win::enter_thread();
        match win::Camera::open() {
            Ok(camera) => {
                ready.send(Ok(())).ok();
                run(&shared, camera);
            }
            Err(error) => _ = ready.send(Err(Error::Server(format!("Windows can't read the pixels: {error}")))),
        }
    })?;
    let ended = |_| Err(Error::Server("its thread ended".to_owned()));
    is_ready.recv().unwrap_or_else(ended)
}

fn run(shared: &Arc<Shared>, mut camera: win::Camera) {
    let mut films = HashMap::new();
    let mut before: Vec<Shown> = Vec::new();
    let mut last = Frame::default();
    while shared.alive.load(Ordering::Acquire) {
        {
            let news = lock(&shared.news);
            let waited = shared.ring.wait_timeout_while(news, PAUSE, |news| !*news);
            *waited.unwrap_or_else(std::sync::PoisonError::into_inner).0 = false;
        }
        if !shared.watched.load(Ordering::Acquire) {
            films.clear();
            continue;
        }
        let shown = lock(&shared.seen).shown.clone();
        let mut is_new = shown != before;
        films.retain(|window, _| shown.iter().any(|shown| shown.window == *window));
        for place in &shown {
            is_new |= expose(shared, &mut camera, &mut films, place.window);
        }
        if !is_new {
            continue;
        }
        // The browser window is the lowest: a menu alone is no page.
        if shown
            .first()
            .is_none_or(|main| films.get(&main.window).is_none_or(|film| film.layer.is_none()))
        {
            continue;
        }
        let display = lock(&shared.seen).size;
        let Some((main, others)) = shown.split_first() else {
            continue;
        };
        let Some(main_layer) = film_of(&films, *main) else {
            continue;
        };
        // The browser window has a least width: when the column is narrower, its picture is scaled to the column.
        let sx = f64::from(main_layer.width) / f64::from(display.0.max(1));
        let sy = f64::from(main_layer.height) / f64::from(display.1.max(1));
        let mut layers: Vec<Layer> = vec![fit(main, &main_layer, sx, sy)];
        for place in others {
            if let Some(layer) = film_of(&films, *place) {
                layers.push(fit(place, &layer, sx, sy));
            }
        }
        before = shown;
        lock(&shared.seen).picture = (main_layer.width, main_layer.height);
        let frame = layers::compose(&layers);
        let Some(changed) = layers::difference(&last, &frame) else {
            continue;
        };
        trace(
            shared,
            &format!(
                "frame {}x{} changed {}x{} at {},{}",
                frame.width(),
                frame.height(),
                changed.width,
                changed.height,
                changed.x,
                changed.y
            ),
        );
        last.clone_from(&frame);
        let mut seen = lock(&shared.seen);
        // The picture from before stays while there is none.
        seen.changed = Some(match seen.changed {
            Some(before) if (seen.frame.width(), seen.frame.height()) == (frame.width(), frame.height()) => {
                before.with(changed)
            }
            None if (seen.frame.width(), seen.frame.height()) == (frame.width(), frame.height()) => changed,
            _ => frame.whole().unwrap_or(changed),
        });
        seen.windows.drawn = true;
        seen.frame = frame;
        drop(seen);
        shared.tell();
    }
}

/// Takes the newest picture of a window. Whether there is one.
fn expose(shared: &Arc<Shared>, camera: &mut win::Camera, films: &mut HashMap<isize, Film>, window: isize) -> bool {
    if let Entry::Vacant(place) = films.entry(window) {
        // A window that just closed can't be read.
        let Ok(reel) = camera.film(window, ringer(shared)) else {
            return false;
        };
        place.insert(Film { reel, layer: None });
    }
    let Some(film) = films.get_mut(&window) else {
        return false;
    };
    let picture = camera.develop(&film.reel).or_else(|_| {
        // Another size. A page that stands still gives no further picture: a new reel starts with one. The layer stays till then.
        film.reel = camera.film(window, ringer(shared))?;
        camera.develop(&film.reel)
    });
    let Ok(Some((width, height, pixels))) = picture else {
        return false;
    };
    film.layer = Some(Layer {
        left: 0,
        top: 0,
        width,
        height,
        pixels,
    });
    true
}

/// Wakes the thread for each new picture.
fn ringer(shared: &Arc<Shared>) -> impl Fn() + Send + Sync + 'static {
    let shared = Arc::downgrade(shared);
    move || {
        if let Some(shared) = shared.upgrade() {
            shared.ring();
        }
    }
}

/// Writes a line to the file named by `SPIDAIR_DESK_TRACE`, for timing on a real machine.
fn trace(shared: &Arc<Shared>, line: &str) {
    static ONCE: std::sync::OnceLock<Option<std::fs::File>> = std::sync::OnceLock::new();
    let _ = shared;
    let file = ONCE.get_or_init(|| {
        std::env::var_os("SPIDAIR_DESK_TRACE")
            .and_then(|path| std::fs::OpenOptions::new().append(true).create(true).open(path).ok())
    });
    if let Some(mut file) = file.as_ref().and_then(|file| file.try_clone().ok()) {
        use std::io::Write as _;
        let _ = writeln!(
            file,
            "{} {line}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |d| d.as_millis())
        );
    }
}

/// The picture of a window that is shown.
fn film_of(films: &HashMap<isize, Film>, place: Shown) -> Option<Layer> {
    layer(films.get(&place.window)?, place)
}

/// A window's picture scaled and put at its place in the column.
#[expect(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "pixels and places fit a u32 and an i32: they come from windows on a screen"
)]
fn fit(place: &Shown, layer: &Layer, sx: f64, sy: f64) -> Layer {
    let (width, height) = (
        ((f64::from(layer.width) / sx).round() as u32).max(1),
        ((f64::from(layer.height) / sy).round() as u32).max(1),
    );
    let mut scaled = layers::scale(layer, (width, height));
    scaled.left = (f64::from(place.left) / sx).round() as i32;
    scaled.top = (f64::from(place.top) / sy).round() as i32;
    scaled
}

fn layer(film: &Film, place: Shown) -> Option<Layer> {
    let mut layer = film.layer.clone()?;
    (layer.left, layer.top) = (place.left, place.top);
    Some(layer)
}

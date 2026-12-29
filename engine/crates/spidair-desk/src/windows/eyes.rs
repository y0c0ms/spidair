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
        let layers: Vec<Layer> = shown
            .iter()
            .filter_map(|place| layer(films.get(&place.window)?, *place))
            .collect();
        before = shown;
        let frame = layers::compose(&layers);
        let Some(changed) = layers::difference(&last, &frame) else {
            continue;
        };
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

fn layer(film: &Film, place: Shown) -> Option<Layer> {
    let mut layer = film.layer.clone()?;
    (layer.left, layer.top) = (place.left, place.top);
    Some(layer)
}

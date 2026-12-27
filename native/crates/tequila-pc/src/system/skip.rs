//! Films the player does not want to see (docs/PC_SYSTEM.md, "Films"): those before the menu, and the moving pictures of the menu.
//!
//! The library opens a film as ever. One that is left out is put on its last picture before its first one is shown, and none of it is unpacked: the
//! engine sees that it is over and goes on. It still shows the film's memory for some frames, and nought in there is green: we make it black. Only
//! the functions the engine calls for an open film are ours, and all of them take the film first and three plain arguments at the most, so four are
//! handed on as they are. Once there is a player every film plays: a mission waits for its own, and a television that is on where the game was saved
//! opens its films before the first picture of the world is drawn. (Left out, they were green for as long as they were open.)
//! From Darner's `bink.rs` by C-GDev (GPL-3.0-or-later).
use std::collections::HashMap;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicUsize, Ordering::*};
use std::time::Instant;

use super::tasks::lock;

/// 0: all play; 1: those that play once are left out; 2: those that begin again as well.
static WHICH: AtomicU8 = AtomicU8::new(0);

pub(crate) fn skip_films(which: u8) {
    WHICH.store(which, Relaxed);
}

/// How the library's description of an open film begins.
#[repr(C)]
struct Film {
    width: u32,
    height: u32,
    pictures: u32,
    /// The one it shows, from 1; and the one before.
    now: u32,
    last: u32,
    _rate: [u32; 2],
    _error: u32,
    flags: u32,
}
const _: () = assert!(std::mem::offset_of!(Film, flags) == 0x20);
/// It begins again after its last picture.
const AGAIN: u32 = 0x80;

type Call = extern "system" fn(*mut Film, usize, usize, usize) -> usize;

/// The library's functions, ours in their place, and theirs.
const NAMES: [&str; 10] = [
    "BinkClose",
    "BinkWait",
    "BinkShouldSkip",
    "BinkDoFrame",
    "BinkDoFrameAsync",
    "BinkDoFrameAsyncMulti",
    "BinkDoFrameAsyncWait",
    "BinkNextFrame",
    "BinkGoto",
    "BinkRegisterFrameBuffers",
];
// (There is no picture to wait for, to pass over or to go to; and what is begun is done.)
const OURS: [Call; 10] = [close, of::<1, 0>, of::<2, 0>, of::<3, 0>, of::<4, 1>, of::<5, 1>, of::<6, 1>, of::<7, 0>, of::<8, 0>, memory];
static THEIRS: [AtomicUsize; 10] = [const { AtomicUsize::new(0) }; 10];

/// Whoever is to be called for the library's function `name`, which is at `at`.
pub(super) fn instead(name: &str, at: usize) -> usize {
    let Some(i) = NAMES.iter().position(|&n| n == name) else { return at };
    THEIRS[i].store(at, Release);
    OURS[i] as usize
}

/// The open films that were looked at, and whether each is left out.
static OPEN: Mutex<Option<HashMap<usize, (bool, Option<Instant>)>>> = Mutex::new(None);

/// Whether the game is past what may be left out. The `first` film is the one it opens with, whatever is said of a player.
fn in_the_world(drawn: bool, player: bool, first: bool) -> bool {
    drawn || player && !first
}

fn left_out(which: u8, again: bool, pictures: u32, in_the_world: bool) -> bool {
    pictures > 0 && !in_the_world && (which == 2 || which == 1 && !again)
}

fn is_left_out(film: *mut Film) -> bool {
    if film.is_null() {
        return false;
    }
    let mut open = lock(&OPEN);
    let (out, _) = *open.get_or_insert_default().entry(film as usize).or_insert_with(|| {
        // SAFETY: the film the library opened for the engine.
        let Film { width, height, pictures, flags, .. } = unsafe { film.read_unaligned() };
        let again = flags & AGAIN != 0;
        // (Other tests of this process draw worlds of theirs.)
        static FIRST: AtomicBool = AtomicBool::new(true);
        let first = FIRST.swap(false, Relaxed);
        let in_the_world = !cfg!(test) && in_the_world(crate::render::frames::world_drawn(), tequila_input::has_player(), first);
        let out = left_out(WHICH.load(Relaxed), again, pictures, in_the_world);
        let what = if out { "left out" } else { "played" };
        tracing::info!("films: one of {width}x{height} with {pictures} pictures{} is {what}", if again { ", over and over," } else { "" });
        let began = (!again && !in_the_world).then(|| {
            crate::render::frames::loading("intro opened");
            Instant::now()
        });
        (out, began)
    });
    if out {
        // SAFETY: as above; the engine reads these, and the library does nothing with this film any more but close it.
        unsafe { ((*film).now, (*film).last) = ((*film).pictures, (*film).pictures) };
    }
    out
}

fn theirs(i: usize) -> Call {
    // SAFETY: ours is called only where `instead` put it, and that has theirs from then on.
    unsafe { std::mem::transmute::<usize, Call>(THEIRS[i].load(Acquire)) }
}

/// The function `I`, which answers `DONE` for a film that is left out.
extern "system" fn of<const I: usize, const DONE: usize>(film: *mut Film, a: usize, b: usize, c: usize) -> usize {
    if is_left_out(film) { DONE } else { theirs(I)(film, a, b, c) }
}

/// Where a film's pictures go, as the engine describes it to the library.
#[repr(C)]
struct Memory {
    sets: i32,
    /// Of the brightness, and of each of the two colours.
    bright: [u32; 2],
    colour: [u32; 2],
    now: u32,
    planes: [[Plane; 5]; 3],
}
#[repr(C)]
#[derive(Clone, Copy)]
struct Plane {
    at: *mut u8,
    there: u32,
    pitch: u32,
}
const _: () = assert!(std::mem::offset_of!(Memory, planes) == 0x18 && size_of::<Plane>() == 16);

/// Black, in every set: no brightness, and colours in the middle of their range. (What else a film may have says nothing about the colour.)
///
/// # Safety
/// The planes that are there can be written for as many rows as is said.
unsafe fn blacken(memory: &Memory) {
    for set in memory.planes.iter().take(memory.sets.max(0) as usize) {
        for (plane, rows, value) in [(set[0], memory.bright[1], 0), (set[1], memory.colour[1], 0x80), (set[2], memory.colour[1], 0x80)] {
            if plane.there != 0 && !plane.at.is_null() {
                // SAFETY: by contract.
                unsafe { plane.at.write_bytes(value, plane.pitch as usize * rows as usize) };
            }
        }
    }
}

/// The engine says where the pictures go, before the first one. Nobody writes any for a film that is left out.
extern "system" fn memory(film: *mut Film, a: usize, b: usize, c: usize) -> usize {
    if a != 0 && is_left_out(film) {
        // SAFETY: the engine's description of memory it made for the library to write to.
        unsafe { blacken(&*(a as *const Memory)) };
    }
    theirs(9)(film, a, b, c)
}

extern "system" fn close(film: *mut Film, a: usize, b: usize, c: usize) -> usize {
    // (Another film may lie in its place.)
    let was = lock(&OPEN).as_mut().and_then(|open| open.remove(&(film as usize)));
    let result = theirs(0)(film, a, b, c);
    if let Some((skipped, Some(began))) = was {
        tracing::info!(skipped, ms = began.elapsed().as_millis() as u64, "loading: intro lifetime");
        crate::render::frames::loading("intro closed");
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn films_are_left_out_only_before_the_world() {
        assert_eq!([0, 1, 2].map(|which| left_out(which, false, 300, false)), [false, true, true]);
        assert_eq!([0, 1, 2].map(|which| left_out(which, true, 300, false)), [false, false, true]);
        assert!(!left_out(2, false, 300, true) && !left_out(2, false, 0, false));
    }

    /// A television that is on where the game was saved: its films are opened when there is a player, but no picture of the world yet.
    #[test]
    fn a_film_plays_once_there_is_a_player_but_for_the_first() {
        assert!(in_the_world(false, true, false) && in_the_world(true, false, true) && in_the_world(true, true, false));
        assert!(!in_the_world(false, true, true) && !in_the_world(false, false, false));
    }

    #[test]
    fn the_memory_of_a_film_left_out_is_black() {
        let mut bytes = vec![7u8; 3 * 100];
        let at = bytes.as_mut_ptr();
        let none = Plane { at: std::ptr::null_mut(), there: 0, pitch: 0 };
        // Two sets of 8 by 4 with colours of 4 by 2, in rows of 10 and 5 bytes; the fourth plane is there, too, and the last set is not in use.
        // SAFETY: within the bytes.
        let plane = |from: usize, pitch| Plane { at: unsafe { at.add(from) }, there: 1, pitch };
        let set = |from| [plane(from, 10), plane(from + 40, 5), plane(from + 50, 5), plane(from + 60, 10), none];
        let memory = Memory { sets: 2, bright: [8, 4], colour: [4, 2], now: 0, planes: [set(0), set(100), set(200)] };
        // SAFETY: as described.
        unsafe { blacken(&memory) };
        for set in bytes[..200].chunks(100) {
            assert!(set[..40].iter().all(|&b| b == 0) && set[40..60].iter().all(|&b| b == 0x80) && set[60..].iter().all(|&b| b == 7));
        }
        assert!(bytes[200..].iter().all(|&b| b == 7));
    }

    #[test]
    fn a_film_left_out_is_on_its_last_picture_and_the_others_are_the_librarys() {
        extern "system" fn library(_: *mut Film, a: usize, _: usize, c: usize) -> usize {
            a + c
        }
        let call = |name: &str| -> Call {
            // SAFETY: a function of this kind on both sides.
            unsafe { std::mem::transmute::<usize, Call>(instead(name, library as *const () as usize)) }
        };
        let [wait, begin, next, close] = ["BinkWait", "BinkDoFrameAsync", "BinkNextFrame", "BinkClose"].map(call);
        assert_eq!(instead("BinkOpen", 7), 7);
        let film = |flags| Film { width: 3840, height: 2160, pictures: 450, now: 1, last: 0, _rate: [30, 1], _error: 0, flags };
        let (mut once, mut over) = (film(0), film(AGAIN));
        skip_films(1);
        assert_eq!((wait(&mut once, 40, 0, 2), begin(&mut once, 40, 0, 2), next(&mut once, 0, 0, 0)), (0, 1, 0));
        assert_eq!((once.now, once.last), (450, 450));
        assert_eq!((wait(&mut over, 40, 0, 2), over.now), (42, 1));
        // A film that is open stays as it was looked at; the next one in its place is looked at anew.
        skip_films(0);
        assert_eq!(wait(&mut once, 40, 0, 2), 0);
        assert_eq!(close(&mut once, 40, 0, 2), 42);
        assert_eq!(wait(&mut once, 40, 0, 2), 42);
        close(&mut once, 0, 0, 0);
        close(&mut over, 0, 0, 0);
    }
}

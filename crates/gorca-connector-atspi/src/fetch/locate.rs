// SPDX-License-Identifier: GPL-3.0-or-later
//! The pointer resolver (ADR-0025 section 2.4): a node, or a character of a text node, to the point a
//! pointer must be put on, described in the toplevel's own AT-SPI coordinate space plus what the
//! pointer sink needs to find the window (pid, title, the toplevel's origin and size, and whether
//! children are reported in device pixels). The core never sees stage coordinates; the sink maps this
//! to the compositor (`gorca-shell-helper`, WM-1..4).
//!
//! Target point: the centre of the character's rectangle for a text offset (the line's, for the end of a
//! line), else the centre of the node's extents, clipped to the toplevel and to every scrolling ancestor
//! (an empty intersection means the object is off screen: "no location"). A node that is not SHOWING has no
//! location, unless its own `Text` character extents give a sane rectangle (Gecko reports negative Component
//! extents and inconsistent SHOWING for visible text anchors); then that rectangle is used and the hit test is
//! still required. The application's own hit test (`GetAccessibleAtPoint`), where it has one, must put the point
//! on the node or inside it. The extents are what the application reported; the sink's window guard and
//! occlusion check are the last safety net, so a stale or wrong rectangle is refused, not clicked.

use std::sync::Arc;
use std::time::{Duration, Instant};

use gorca_connector_api::{BackendError, BackendReply, LocateAim};
use gorca_dbus::DbusError;
use gorca_model::{NodeKey, Point, Rect};
use gorca_output_api::{ChildSpace, PointTarget, ToplevelHint};
use gorca_rt::{BoxFuture, Deadline};

use super::review::sane_rect;
use super::{CallCx, backend_error, resolve};

/// Ancestors walked to find the toplevel (a frame or window); a cycle or a very deep tree stops here.
const MAX_DEPTH: usize = 64;

/// The target point of a rectangle: the centre of what is left of it after clipping to every rectangle of `clips`
/// (the toplevel, when it is in the same space as the object, and the scrolling ancestors), `None` when nothing
/// is left: the object is scrolled or clipped out of view.
#[derive(Copy, Clone, Debug, PartialEq)]
struct Visible {
    x0: f64,
    y0: f64,
    x1: f64,
    y1: f64,
}

fn visible_rect(r: Rect, clips: &[Rect]) -> Option<Visible> {
    let mut x0 = f64::from(r.x);
    let mut y0 = f64::from(r.y);
    let mut x1 = x0 + f64::from(r.w);
    let mut y1 = y0 + f64::from(r.h);
    for c in clips {
        x0 = x0.max(f64::from(c.x));
        y0 = y0.max(f64::from(c.y));
        x1 = x1.min(f64::from(c.x) + f64::from(c.w));
        y1 = y1.min(f64::from(c.y) + f64::from(c.h));
    }
    if x1 <= x0 || y1 <= y0 {
        return None;
    }
    Some(Visible { x0, y0, x1, y1 })
}

#[cfg(test)]
pub(crate) fn target_point(r: Rect, clips: &[Rect]) -> Option<(f64, f64)> {
    let v = visible_rect(r, clips)?;
    Some((f64::midpoint(v.x0, v.x1), f64::midpoint(v.y0, v.y1)))
}

/// Candidate points for an aim, the preferred point first. A centre aim samples the visible
/// rectangle: the centre first, then edge and corner interiors so a floating composer, selection
/// toolbar or page overlay covering one part does not hide the rest (probe7 overlay hazard); the
/// primary point uses the legacy hit-test policy and every fallback sample must match the target
/// fail closed without hitting an interactive descendant, so a covered target with no safe point
/// refuses the click. An explicit `At` point stays exact; an `Outside` aim keeps its strip point
/// first and adds samples that are outside the excluded rectangle.
fn target_points(r: Rect, clips: &[Rect], aim: &Aim, excluded: Option<Rect>) -> Vec<(f64, f64)> {
    const SAMPLES: [(u16, u16); 9] = [
        (500, 500),
        (500, 50),
        (500, 950),
        (50, 500),
        (950, 500),
        (50, 50),
        (950, 50),
        (50, 950),
        (950, 950),
    ];
    let mut out = Vec::with_capacity(SAMPLES.len());
    let push = |p: Option<(f64, f64)>, out: &mut Vec<(f64, f64)>| {
        if let Some(p) = p
            && !out.contains(&p)
        {
            out.push(p);
        }
    };
    match aim {
        Aim::Centre => {
            for (x, y) in SAMPLES {
                push(target_point_at(r, clips, x, y), &mut out);
            }
        }
        Aim::At { x, y } => push(target_point_at(r, clips, *x, *y), &mut out),
        Aim::Outside(_) => {
            if let Some(e) = excluded {
                push(target_point_outside(r, clips, e), &mut out);
            }
            let visible_excluded = excluded.and_then(|e| visible_rect(e, clips));
            for (sx, sy) in SAMPLES {
                if let Some(p) = target_point_at(r, clips, sx, sy)
                    && visible_excluded
                        .is_none_or(|e| p.0 < e.x0 || p.0 > e.x1 || p.1 < e.y0 || p.1 > e.y1)
                {
                    push(Some(p), &mut out);
                }
            }
        }
    }
    out
}

/// A point at `(x, y)` in 1/1000 of the visible rectangle, kept strictly inside it (0 and 1000
/// are the interior points at the edges, 500 the centre).
pub(crate) fn target_point_at(r: Rect, clips: &[Rect], x: u16, y: u16) -> Option<(f64, f64)> {
    let v = visible_rect(r, clips)?;
    let axis = |a: f64, b: f64, m: u16| {
        let span = b - a;
        if span <= 1.0 {
            f64::midpoint(a, b)
        } else {
            a + 0.5 + (span - 1.0) * f64::from(m.min(1000)) / 1000.0
        }
    };
    Some((axis(v.x0, v.x1, x), axis(v.y0, v.y1, y)))
}

/// A point inside `r`'s visible rectangle and outside `excluded`'s visible rectangle; the widest
/// strip of the target not covered by the excluded rectangle wins. `None` when the excluded
/// rectangle covers all of the target visible area.
pub(crate) fn target_point_outside(r: Rect, clips: &[Rect], excluded: Rect) -> Option<(f64, f64)> {
    let t = visible_rect(r, clips)?;
    let Some(e) = visible_rect(excluded, clips) else {
        return Some((f64::midpoint(t.x0, t.x1), f64::midpoint(t.y0, t.y1)));
    };
    let ex0 = e.x0.max(t.x0);
    let ey0 = e.y0.max(t.y0);
    let ex1 = e.x1.min(t.x1);
    let ey1 = e.y1.min(t.y1);
    if ex1 <= ex0 || ey1 <= ey0 {
        return Some((f64::midpoint(t.x0, t.x1), f64::midpoint(t.y0, t.y1)));
    }
    let mut best: Option<(f64, (f64, f64))> = None;
    let mut consider = |x0: f64, y0: f64, x1: f64, y1: f64| {
        if x1 <= x0 || y1 <= y0 {
            return;
        }
        let area = (x1 - x0) * (y1 - y0);
        let p = (f64::midpoint(x0, x1), f64::midpoint(y0, y1));
        if best.is_none_or(|(a, _)| area > a) {
            best = Some((area, p));
        }
    };
    consider(t.x0, t.y0, ex0, t.y1);
    consider(ex1, t.y0, t.x1, t.y1);
    consider(t.x0, t.y0, t.x1, ey0);
    consider(t.x0, ey1, t.x1, t.y1);
    best.map(|(_, p)| p)
}

/// Where an aimed `Locate` points, with the excluded node already resolved to its path.
#[derive(Clone, Debug)]
enum Aim {
    Centre,
    At { x: u16, y: u16 },
    Outside(Arc<str>),
}

/// `Locate`: see the module docs.
pub(super) async fn locate(
    cx: &CallCx,
    node: NodeKey,
    offset: Option<u32>,
    strict: bool,
    aim: LocateAim,
    dl: Deadline,
) -> Result<BackendReply, BackendError> {
    let n = resolve(cx, node)?;
    let aim = match aim {
        LocateAim::Centre => Aim::Centre,
        LocateAim::At { x, y } => Aim::At { x, y },
        LocateAim::Outside { node: excluded } => {
            let e = resolve(cx, excluded)?;
            if e.key.app != cx.app {
                return Err(BackendError::Unresolved);
            }
            Aim::Outside(e.path)
        }
    };
    let target = locate_path(&cx.caller, &n.path, offset, strict, aim, dl, |bus, path| {
        cx.resolve_ref(bus, path).map(|r| r.path)
    })
    .await?;
    Ok(BackendReply::Target(target))
}

const HIT_CALLS: usize = 8;
const HIT_STEP: Duration = Duration::from_millis(50);

/// `HitTest`: descend from `root` to the deepest object the application itself reports at
/// `point` (in the coordinate space of the window `root` belongs to). GTK3 answers the direct
/// child of the asked container, Gecko/Blink the deepest object, so the question is repeated on
/// every answer until the object answers itself or nothing. A foreign reference or an error is
/// not followed: nothing is returned and the review position stays where it is.
pub(super) async fn hit_test(
    cx: &CallCx,
    root: NodeKey,
    point: Point,
    dl: Deadline,
) -> Result<BackendReply, BackendError> {
    let n = resolve(cx, root)?;
    let mut cur: Arc<str> = n.path;
    let mut descended = false;
    for _ in 0..HIT_CALLS {
        let now = Instant::now();
        if dl.expired(now) {
            break;
        }
        let step = Deadline(dl.0.min(now + HIT_STEP));
        let answer = match cx
            .caller
            .accessible_at_point(&cur, point.x, point.y, step)
            .await
        {
            Ok(Some((bus, path))) => cx.resolve_ref(&bus, &path).map(|r| r.path),
            Ok(None) | Err(_) => None,
        };
        match answer {
            Some(next) if next != cur => {
                cur = next;
                descended = true;
            }
            Some(_) | None => break,
        }
    }
    if !descended {
        return Ok(BackendReply::Hit(None));
    }
    let key = NodeKey {
        app: cx.app,
        local: gorca_dbus::drain::local_id(&cur),
    };
    cx.paths.insert(key, &cur);
    Ok(BackendReply::Hit(Some(key)))
}

/// The resolver for one object, independent of the connector's path table: `parent_of` turns the
/// `(bus, path)` of an ancestor into a path we may call (refusing other bus names).
async fn locate_path(
    c: &super::caller::Caller,
    start: &Arc<str>,
    offset: Option<u32>,
    strict: bool,
    aim: Aim,
    dl: Deadline,
    parent_of: impl Fn(&str, &str) -> Option<Arc<str>>,
) -> Result<PointTarget, BackendError> {
    let pid = c.pid().ok_or(BackendError::NotSupported)?;
    // A node that is not SHOWING (hidden, or a list row the toolkit has unmapped) normally has
    // no place on screen; a sane character rectangle from its own Text interface is the Gecko
    // exception, checked by `target_rect` and forced through the hit test below.
    let showing = c
        .state(start, dl)
        .await
        .ok()
        .map(|words| has_state(&words, atspi::State::Showing));
    let target = target_rect(c, start, offset, showing, dl).await?;
    let rect = target.rect;
    // M-4 (G-3): a char-extents fallback, a not-SHOWING node, or an unknown SHOWING state is
    // never clicked on an unverified guess. Its hit test is mandatory and fail-closed regardless
    // of the request's explicit-mouse strictness.
    let must_verify = strict || target.fallback;
    // The toplevel: the first ancestor (or the node itself) that is a frame or a window; on the way up the
    // rectangles of the scrolling ancestors (scroll panes, viewports, documents) that clip the object.
    let mut path: Arc<str> = Arc::clone(start);
    let mut top_path: Option<Arc<str>> = None;
    let mut clips: Vec<Rect> = Vec::new();
    for depth in 0..MAX_DEPTH {
        let raw = c.role(&path, dl).await.map_err(|e| backend_error(&e))?;
        if is_toplevel_role(raw) {
            top_path = Some(Arc::clone(&path));
            break;
        }
        if depth > 0
            && is_clipping_role(raw)
            && let Ok((x, y, w, h)) = c.extents_window(&path, dl).await
            && let Some(r) = sane_rect(x, y, w, h)
        {
            clips.push(r);
        }
        let Some((bus, parent)) = c
            .parent_ref(&path, dl)
            .await
            .map_err(|e| backend_error(&e))?
        else {
            break;
        };
        // An ancestor in another process must not aim our calls elsewhere.
        let Some(next) = parent_of(&bus, &parent) else {
            break;
        };
        path = next;
    }
    let top_path = top_path.ok_or(BackendError::NotSupported)?;
    let (tx, ty, tw, th) = c
        .extents_window(&top_path, dl)
        .await
        .map_err(|e| backend_error(&e))?;
    let top_rect = sane_rect(tx, ty, tw, th).ok_or(BackendError::NotSupported)?;
    let title = c
        .name_of(c.bus_name(), &top_path, dl)
        .await
        .map_err(|e| backend_error(&e))?;
    let device = c.children_in_device_pixels();
    // The toplevel is the active window (`ACTIVE`): a tie between identical windows may then be broken by focus.
    let active = c
        .state(&top_path, dl)
        .await
        .is_ok_and(|words| has_state(&words, atspi::State::Active));
    // The toplevel's own rectangle is logical when its children are in device pixels: it cannot clip them
    // (the scrolling ancestors, which are in the children's space, do; the sink's window guard checks the rest).
    if !device {
        clips.push(top_rect);
    }
    // A strict request (a click the user did not aim) or a char-extents fallback goes to the
    // active window only: an answer for a window the user has left is not acted on (M-4).
    if must_verify && !active {
        return Err(BackendError::Protocol(
            gorca_connector_api::LOCATE_STALE.to_owned(),
        ));
    }
    let excluded_rect = match &aim {
        Aim::Outside(excluded) => Some(target_rect(c, excluded, None, None, dl).await?.rect),
        Aim::Centre | Aim::At { .. } => None,
    };
    let points = target_points(rect, &clips, &aim, excluded_rect);
    let Some(&primary) = points.first() else {
        return Err(BackendError::NotSupported);
    };
    let hit_aim = match &aim {
        Aim::Centre => HitAim::Centre,
        Aim::At { .. } => HitAim::Aimed { excluded: None },
        Aim::Outside(excluded) => HitAim::Aimed {
            excluded: Some(excluded.as_ref()),
        },
    };
    // Hit test: where the application itself says the point belongs to must be the object or inside it. Not for
    // Chromium/Electron (quirk `blink-hit-test`): their `GetAccessibleAtPoint` answers an object of another branch
    // (measured: an unrelated node of the page for a point on a button), so the document clip and the sink's pick
    // are the checks there.
    // A strict request asks the hit test in every engine (a page-drawn overlay is not a window, the
    // helper cannot see it) and takes an error or a disagreement as "covered". A char-extents
    // fallback also asks it in every engine and fails closed on an error, an empty answer or a
    // disagreement (M-4 / ADR-0028 G-3): an unverified fallback is never clicked.
    let (x, y) = if !device || must_verify {
        // Try the centre, then edge and corner interiors of the visible target: a floating
        // composer or overlay may cover one point while the target itself is exposed at
        // another. Every candidate goes through the same target/inside/direct-parent check; if
        // none verifies, the click is refused (probe7 overlay hazard, M-4).
        let Some(point) = first_verified_point(
            c,
            &top_path,
            start,
            &points,
            hit_aim,
            must_verify,
            dl,
            &parent_of,
        )
        .await
        else {
            return Err(BackendError::Protocol(if strict {
                gorca_connector_api::LOCATE_COVERED.to_owned()
            } else {
                "hit test disagrees".to_owned()
            }));
        };
        point
    } else {
        primary
    };
    Ok(PointTarget::Window {
        top: ToplevelHint {
            pid,
            title: Arc::from(title.as_str()),
            atspi_origin: (top_rect.x, top_rect.y),
            atspi_size: (
                i32::try_from(top_rect.w).unwrap_or(i32::MAX),
                i32::try_from(top_rect.h).unwrap_or(i32::MAX),
            ),
            child_space: if device {
                ChildSpace::DevicePixels
            } else {
                ChildSpace::Toplevel
            },
            // The registration's own pid (`GetConnectionCredentials`): never a bus proxy's here. A
            // Flatpak application (proxy pid) is not matched until it is verified as such.
            pid_is_proxy: false,
            active,
        },
        x,
        y,
    })
}

/// A target rectangle plus whether it came from the Gecko char-extents fallback (M-4): the node
/// was not confirmed SHOWING, or a whole-node target had to use its character extents because the
/// component extents were missing or invalid. A fallback target requires a closed hit test.
#[derive(Copy, Clone, Debug, PartialEq)]
struct TargetRect {
    rect: Rect,
    fallback: bool,
}

/// Pick the rectangle to aim at from the two sources. A node explicitly not SHOWING is only
/// accepted through a sane rectangle from its own Text interface; otherwise the component
/// extents win for a whole-node target and the character extents for an offset target.
fn choose_target_rect(
    offset: Option<u32>,
    showing: Option<bool>,
    component: Option<Rect>,
    text: Option<Rect>,
) -> Result<TargetRect, BackendError> {
    if showing == Some(false) {
        return text
            .map(|rect| TargetRect {
                rect,
                fallback: true,
            })
            .ok_or_else(|| BackendError::Protocol("not showing".to_owned()));
    }
    let (picked, fallback) = if offset.is_some() {
        match (text, component) {
            (Some(t), _) => (t, showing != Some(true)),
            (None, Some(c)) => (c, showing != Some(true)),
            (None, None) => return Err(BackendError::NotSupported),
        }
    } else {
        match (component, text) {
            (Some(c), _) => (c, showing != Some(true)),
            (None, Some(t)) => (t, true),
            (None, None) => return Err(BackendError::NotSupported),
        }
    };
    Ok(TargetRect {
        rect: picked,
        fallback,
    })
}

/// The rectangle to aim at: the character's for a text offset, the node's own otherwise. A
/// character with no rectangle (the end of a line, an empty line) takes the rectangle of its
/// line, then of the character before it, so the pointer lands on the caret's line and never on
/// the node's centre; only an empty text (offset 0) uses the node's extents, there is no other
/// line. Without an offset, invalid component extents (Gecko's negative rectangle) fall back to
/// character 0 of the node's own text; a showing node still prefers its component extents.
async fn target_rect(
    c: &super::caller::Caller,
    start: &Arc<str>,
    offset: Option<u32>,
    showing: Option<bool>,
    dl: Deadline,
) -> Result<TargetRect, BackendError> {
    if let Some(off) = offset {
        let o = crate::text::wire_offset_checked(c, start, off, dl).await?;
        let char_end = o.saturating_add(1).min(crate::text::WIRE_MAX);
        let mut text = None;
        if char_end > o
            && let Ok((x, y, w, h)) = c.range_extents(start, o, char_end, dl).await
            && let Some(r) = sane_rect(x, y, w, h)
        {
            text = Some(r);
        }
        if text.is_none()
            && let Ok((_, ls, le)) = c.line_at(start, o, dl).await
        {
            let (ls, le) = (
                ls.clamp(0, crate::text::WIRE_MAX),
                le.clamp(0, crate::text::WIRE_MAX),
            );
            if le > ls
                && let Ok((x, y, w, h)) = c.range_extents(start, ls, le, dl).await
                && let Some(r) = sane_rect(x, y, w, h)
            {
                text = Some(r);
            }
        }
        if text.is_none()
            && o > 0
            && let Ok((x, y, w, h)) = c.range_extents(start, o - 1, o, dl).await
            && let Some(r) = sane_rect(x, y, w, h)
        {
            text = Some(r);
        }
        let component = if o == 0 && showing != Some(false) {
            match c.extents_window(start, dl).await {
                Ok((x, y, w, h)) => sane_rect(x, y, w, h),
                Err(e) => return Err(backend_error(&e)),
            }
        } else {
            None
        };
        return choose_target_rect(Some(off), showing, component, text);
    }
    let component = if showing == Some(false) {
        None
    } else {
        c.extents_window(start, dl)
            .await
            .ok()
            .and_then(|(x, y, w, h)| sane_rect(x, y, w, h))
    };
    let text = if showing == Some(false) || component.is_none() {
        c.range_extents(start, 0, 1, dl)
            .await
            .ok()
            .and_then(|(x, y, w, h)| sane_rect(x, y, w, h))
    } else {
        None
    };
    choose_target_rect(None, showing, component, text)
}

/// What the hit test must accept for this `Locate` aim (ADR-0028 G-3).
#[derive(Clone, Copy, Debug)]
enum HitAim<'a> {
    /// The centre: the target or inside it, or its ordinary direct parent (pre-existing rule).
    Centre,
    /// An aimed point: only the target or a descendant not under the excluded node.
    Aimed { excluded: Option<&'a str> },
}

/// The three application calls the hit-test verdict needs (the real [`Caller`] and test mocks).
trait HitCalls {
    fn accessible_at_point<'a>(
        &'a self,
        path: &'a str,
        x: i32,
        y: i32,
        dl: Deadline,
    ) -> BoxFuture<'a, Result<Option<(String, String)>, DbusError>>;

    fn parent_ref<'a>(
        &'a self,
        path: &'a str,
        dl: Deadline,
    ) -> BoxFuture<'a, Result<Option<(String, String)>, DbusError>>;

    fn role<'a>(&'a self, path: &'a str, dl: Deadline) -> BoxFuture<'a, Result<u32, DbusError>>;
}

impl HitCalls for super::caller::Caller {
    fn accessible_at_point<'a>(
        &'a self,
        path: &'a str,
        x: i32,
        y: i32,
        dl: Deadline,
    ) -> BoxFuture<'a, Result<Option<(String, String)>, DbusError>> {
        Box::pin(super::caller::Caller::accessible_at_point(
            self, path, x, y, dl,
        ))
    }

    fn parent_ref<'a>(
        &'a self,
        path: &'a str,
        dl: Deadline,
    ) -> BoxFuture<'a, Result<Option<(String, String)>, DbusError>> {
        Box::pin(super::caller::Caller::parent_ref(self, path, dl))
    }

    fn role<'a>(&'a self, path: &'a str, dl: Deadline) -> BoxFuture<'a, Result<u32, DbusError>> {
        Box::pin(super::caller::Caller::role(self, path, dl))
    }
}

/// How one candidate point is judged by [`hit_test_ok`].
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum HitPolicy {
    /// The preferred point of a request: an unreadable hit test keeps the legacy fail-open
    /// verdict for a non-strict, non-fallback mouse command; strict requests fail closed.
    Primary { verified: bool },
    /// A fallback sample tried after the preferred point was covered: always fail closed and
    /// never accept an interactive descendant or the target's direct parent.
    Fallback,
}

/// The first candidate point whose application hit test verifies the target. Only the primary
/// point may use the legacy fail-open verdict; every later sample is verified fail closed (MF-1)
/// and rejects interactive descendants and direct-parent answers (MF-2). A covered target with no
/// safe exposed point yields `None` (never a guessed click).
#[allow(clippy::too_many_arguments)]
async fn first_verified_point<C: HitCalls + ?Sized>(
    c: &C,
    top: &Arc<str>,
    start: &Arc<str>,
    points: &[(f64, f64)],
    aim: HitAim<'_>,
    verified: bool,
    dl: Deadline,
    parent_of: &impl Fn(&str, &str) -> Option<Arc<str>>,
) -> Option<(f64, f64)> {
    let mut iter = points.iter();
    let &first = iter.next()?;
    if hit_test_ok(
        c,
        top,
        start,
        first,
        aim,
        HitPolicy::Primary { verified },
        dl,
        parent_of,
    )
    .await
    {
        return Some(first);
    }
    for &(x, y) in iter {
        if dl.expired(Instant::now()) {
            break;
        }
        if hit_test_ok(
            c,
            top,
            start,
            (x, y),
            aim,
            HitPolicy::Fallback,
            dl,
            parent_of,
        )
        .await
        {
            return Some((x, y));
        }
    }
    None
}

/// Does the application's own hit test agree that `at` is on `start` or inside it? Toolkits answer the direct child
/// of the asked container (GTK3) or the deepest object (Gecko, Blink), so the question is repeated on every answer
/// until the object answers itself or nothing. For an explicit mouse command on a confirmed SHOWING target a toolkit
/// with no hit test (an error, a null answer on the toplevel, an object of another process) agrees: the sink's pick
/// is then the only check. A strict request, a fallback target (`verified`), or a fallback candidate (`Fallback`)
/// fails closed on any unreadable or disagreeing answer (M-4 / ADR-0028 G-3): no click without a verified
/// application hit. Fallback candidates also reject interactive descendants and direct-parent answers (MF-2).
#[allow(clippy::too_many_arguments)] // the locate request fields, kept flat like its call sites
async fn hit_test_ok<C: HitCalls + ?Sized>(
    c: &C,
    top: &Arc<str>,
    start: &Arc<str>,
    at: (f64, f64),
    aim: HitAim<'_>,
    policy: HitPolicy,
    dl: Deadline,
    parent_of: &impl Fn(&str, &str) -> Option<Arc<str>>,
) -> bool {
    let fallback = policy == HitPolicy::Fallback;
    let verified = match policy {
        HitPolicy::Primary { verified } => verified,
        HitPolicy::Fallback => true,
    };
    // The fail-open verdict of an unreadable answer: agree only for an explicit mouse command on
    // a normal target (the sink's pick is then the only check); strict, fallback targets and
    // fallback samples fail closed.
    let open = !verified;
    #[allow(clippy::cast_possible_truncation)] // coordinates are below COORD_LIMIT
    let (x, y) = (at.0.round() as i32, at.1.round() as i32);
    let mut cur: Arc<str> = Arc::clone(top);
    for _ in 0..MAX_DEPTH {
        let Ok(answer) = c.accessible_at_point(&cur, x, y, dl).await else {
            return open;
        };
        let next = answer.and_then(|(bus, p)| parent_of(&bus, &p));
        match next {
            // nothing below `cur` at the point: `cur` is the deepest object there
            None if *cur == **top => return open,
            None => break,
            Some(n) if n == cur => break,
            Some(n) => cur = n,
        }
    }
    // `cur` must be `start` or inside it ... and, for an aimed step, not the excluded node or
    // inside it (ADR-0028 G-3).
    let mut path = Arc::clone(&cur);
    for _ in 0..MAX_DEPTH {
        if let HitAim::Aimed {
            excluded: Some(excluded),
        } = aim
            && path.as_ref() == excluded
        {
            return false;
        }
        if path == *start {
            return match aim {
                HitAim::Centre => hit_accepts(HitRel::Inside, None),
                HitAim::Aimed { .. } => true,
            };
        }
        if fallback {
            // MF-2: a fallback point inside an interactive descendant would run that child's
            // handler, not the target's. An unreadable role of a descendant also fails closed.
            match c.role(&path, dl).await {
                Ok(raw) if !interactive_descendant_role(raw) => {}
                Ok(_) | Err(_) => return false,
            }
        }
        match c.parent_ref(&path, dl).await {
            Ok(Some((b, p))) => match parent_of(&b, &p) {
                Some(next) => path = next,
                None => break,
            },
            Ok(None) => break,
            // an object that vanished while asking: no verdict
            Err(_) => return open,
        }
    }
    if fallback || matches!(aim, HitAim::Aimed { .. }) {
        return false;
    }
    // ... or the target's direct parent when that is an ordinary container (GTK3 and Gecko report a label or a text leaf as
    // its parent). Any other answer, an ancestor included, says the target is not at the point (stale extents, an
    // overlay, a row that moved): a disagreement.
    let parent = match c.parent_ref(start, dl).await {
        Ok(Some((b, p))) => parent_of(&b, &p),
        Ok(None) => None,
        Err(_) => return open,
    };
    if parent.as_ref() != Some(&cur) {
        return hit_accepts(HitRel::Other, None);
    }
    match c.role(&cur, dl).await {
        Ok(raw) => hit_accepts(HitRel::DirectParent, Some(raw)),
        Err(_) => open,
    }
}

/// Roles a fallback sample must not land inside: a click at that point would activate the
/// descendant (a link, inline button, quote/jump section, form control) instead of the target.
/// Unknown or invalid roles fail closed too, as does an unreadable role in [`hit_test_ok`].
fn interactive_descendant_role(raw: u32) -> bool {
    use atspi::Role;
    match Role::try_from(raw) {
        Ok(
            Role::Button
            | Role::PushButtonMenu
            | Role::ToggleButton
            | Role::Link
            | Role::MenuItem
            | Role::CheckMenuItem
            | Role::RadioMenuItem
            | Role::CheckBox
            | Role::RadioButton
            | Role::PageTab
            | Role::ComboBox
            | Role::Slider
            | Role::SpinButton
            | Role::Entry
            | Role::PasswordText
            | Role::Section
            | Role::BlockQuote
            | Role::Embedded
            | Role::Unknown
            | Role::Extended
            | Role::Invalid,
        )
        | Err(_) => true,
        Ok(_) => false,
    }
}

/// How the object the application's hit test ended on relates to the target.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum HitRel {
    /// The target itself or one of its descendants.
    Inside,
    /// The target's direct parent.
    DirectParent,
    /// An ancestor further up, or another branch.
    Other,
}

/// The hit test's verdict: the target or inside it agrees; the direct parent agrees only when it is an ordinary
/// container; anything else is a disagreement.
fn hit_accepts(rel: HitRel, parent_role: Option<u32>) -> bool {
    match rel {
        HitRel::Inside => true,
        HitRel::DirectParent => parent_role.is_none_or(parent_answer_ok),
        HitRel::Other => false,
    }
}

/// May the hit test's answer be the target's direct parent of this role? Not a window, frame, document, scroll pane,
/// viewport or inline frame: those contain the target without being at the point.
fn parent_answer_ok(raw_parent_role: u32) -> bool {
    !is_toplevel_role(raw_parent_role) && !is_clipping_role(raw_parent_role)
}

/// A role whose rectangle clips its descendants: scroll panes, viewports, documents and inline frames.
fn is_clipping_role(raw: u32) -> bool {
    use atspi::Role;
    matches!(
        Role::try_from(raw),
        Ok(Role::ScrollPane
            | Role::Viewport
            | Role::DocumentFrame
            | Role::DocumentWeb
            | Role::DocumentText
            | Role::DocumentEmail
            | Role::DocumentSpreadsheet
            | Role::DocumentPresentation
            | Role::InternalFrame)
    )
}

/// Resolve one object of the application at `bus_name` without a connector (tools, end-to-end tests):
/// identifies the toolkit like the app server does, then runs the same resolver as `BackendOp::Locate`.
/// Ancestors are followed only inside `bus_name`.
pub async fn locate_object(
    conn: zbus::Connection,
    bus_name: &str,
    path: &str,
    offset: Option<u32>,
    pid: u32,
    strict: bool,
    dl: Deadline,
) -> Result<PointTarget, BackendError> {
    let bus: Arc<str> = Arc::from(bus_name);
    let c = super::caller::Caller::new(conn, Arc::clone(&bus));
    c.set_pid(Some(pid));
    if let Some((toolkit, app_name)) = c.app_info(dl).await {
        let t = crate::toolkit::Toolkit::classify(&toolkit, &app_name);
        c.set_text_screen_coords(t.text_extents_use_screen_coords());
        c.set_children_in_device_pixels(t.children_in_device_pixels());
    }
    let start: Arc<str> = Arc::from(path);
    locate_path(&c, &start, offset, strict, Aim::Centre, dl, |b, p| {
        (b == &*bus && !p.is_empty()).then(|| Arc::from(p))
    })
    .await
}

/// Is `s` set in the AT-SPI state bit set (two 32-bit words, least significant first)? `atspi::State` values are
/// the bit masks themselves (`Active` is `1 << 1`).
fn has_state(words: &[u32], s: atspi::State) -> bool {
    crate::decode::state_bits(words) & (s as u64) != 0
}

/// A frame, window or dialog: what the compositor shows as a window. Dialogs and menus of GTK3 are
/// their own AT-SPI windows.
fn is_toplevel_role(raw: u32) -> bool {
    use atspi::Role;
    matches!(
        Role::try_from(raw),
        Ok(Role::Frame | Role::Window | Role::Dialog | Role::FileChooser | Role::Alert)
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn r(x: i32, y: i32, w: u32, h: u32) -> Rect {
        Rect { x, y, w, h }
    }

    #[test]
    fn a_rectangle_inside_the_clips_keeps_its_centre() {
        let p = target_point(r(100, 100, 80, 40), &[r(0, 0, 500, 400)]).unwrap();
        assert_eq!(p, (140.0, 120.0));
        assert_eq!(target_point(r(10, 20, 100, 40), &[]), Some((60.0, 40.0)));
    }

    #[test]
    fn a_partly_visible_rectangle_aims_at_its_visible_part() {
        let top = [r(0, 0, 500, 400)];
        let p = target_point(r(-60, 10, 80, 20), &top).unwrap();
        assert_eq!(p, (10.0, 20.0));
        let p = target_point(r(450, 380, 100, 100), &top).unwrap();
        assert_eq!(p, (475.0, 390.0));
    }

    #[test]
    fn a_rectangle_outside_the_toplevel_has_no_location() {
        let top = [r(0, 0, 500, 400)];
        assert_eq!(target_point(r(600, 10, 50, 50), &top), None);
        assert_eq!(target_point(r(-100, -100, 50, 50), &top), None);
        // touching only at an edge is not a visible area
        assert_eq!(target_point(r(500, 10, 50, 50), &top), None);
    }

    #[test]
    fn the_toplevel_origin_may_be_negative_like_an_xwayland_title_bar() {
        let p = target_point(r(230, 250, 20, 24), &[r(0, -38, 500, 438)]).unwrap();
        assert_eq!(p, (240.0, 262.0));
    }

    #[test]
    fn a_row_scrolled_out_of_its_scroll_pane_has_no_location_though_inside_the_window() {
        // window 0..600, a scroll pane 100..300 tall; the row at y 400 is inside the window, not the pane
        let clips = [r(0, 100, 500, 200), r(0, 0, 500, 600)];
        assert_eq!(target_point(r(10, 400, 100, 20), &clips), None);
        // a row half out of the pane aims at the visible half
        let p = target_point(r(10, 290, 100, 20), &clips).unwrap();
        assert_eq!(p, (60.0, 295.0));
    }

    #[test]
    fn device_pixel_children_are_clipped_by_their_own_scrolling_ancestor_only() {
        // Chromium at 1.25: the document is 1200x760 device px; the logical toplevel (960x688) is not a clip
        let doc = [r(0, 100, 1200, 760)];
        let p = target_point(r(375, 358, 200, 75), &doc).unwrap();
        assert_eq!(p, (475.0, 395.5));
        // below the document's visible rectangle: not visible, although inside the device-pixel window
        assert_eq!(target_point(r(375, 900, 200, 75), &doc), None);
    }

    #[test]
    fn a_fraction_aims_inside_the_visible_rectangle_and_500_is_the_centre() {
        let top = [r(0, 0, 500, 400)];
        let rect = r(100, 100, 80, 40);
        assert_eq!(target_point_at(rect, &top, 500, 500), Some((140.0, 120.0)));
        assert_eq!(target_point_at(rect, &top, 0, 0), Some((100.5, 100.5)));
        assert_eq!(
            target_point_at(rect, &top, 1000, 1000),
            Some((179.5, 139.5))
        );
        // Clipped: the fraction is of the visible part, not the off-screen rectangle.
        let p = target_point_at(r(-60, 10, 80, 20), &top, 500, 500).unwrap();
        assert_eq!(p, (10.0, 20.0));
        let p = target_point_at(r(-60, 10, 80, 20), &top, 1000, 0).unwrap();
        assert_eq!(p, (19.5, 10.5));
        assert_eq!(target_point_at(r(600, 10, 50, 50), &top, 500, 500), None);
    }

    #[test]
    fn outside_aim_picks_a_visible_point_of_the_target_not_covered_by_the_descendant() {
        let top = [r(0, 0, 500, 400)];
        // A row 200x60 with the bubble filling its middle 80px: the wider side strip wins.
        let row = r(100, 100, 200, 60);
        let bubble = r(160, 100, 80, 60);
        let (x, y) = target_point_outside(row, &top, bubble).unwrap();
        assert!(x < 160.0 && x > 100.0, "left strip: {x}");
        assert!((100.0..160.0).contains(&y), "inside the row: {y}");
        // A bubble covering the row completely leaves no point.
        assert_eq!(target_point_outside(row, &top, row), None);
        assert_eq!(target_point_outside(row, &top, r(90, 90, 220, 80)), None);
        // A partial overlap leaves the uncovered strips; the chosen point is outside the bubble.
        let (x, y) = target_point_outside(row, &top, r(150, 110, 100, 30)).unwrap();
        assert!(
            x < 150.0 || x > 250.0 || y < 110.0 || y > 140.0,
            "outside the bubble: {x}, {y}"
        );
        // A hidden/outside excluded rectangle does not change the centre.
        assert_eq!(
            target_point_outside(row, &top, r(400, 400, 20, 20)),
            Some((200.0, 130.0))
        );
        // The biggest of the strips wins: a tall bubble leaves a top or bottom strip.
        let tall = r(100, 110, 200, 40);
        let (x, y) = target_point_outside(row, &top, tall).unwrap();
        assert!((100.0..300.0).contains(&x));
        assert!(y < 110.0 && y > 100.0, "top strip: {y}");
        assert_eq!(target_point_outside(r(600, 10, 50, 50), &top, bubble), None);
    }

    #[test]
    fn the_hit_test_accepts_the_target_inside_it_and_an_ordinary_direct_parent_only() {
        use atspi::Role;
        // the target itself, or a descendant of it
        assert!(hit_accepts(HitRel::Inside, None));
        // the direct parent: ordinary container yes, window / frame / document / scroll pane / viewport / iframe no
        assert!(hit_accepts(
            HitRel::DirectParent,
            Some(Role::ListItem as u32)
        ));
        for bad in [
            Role::Window,
            Role::Frame,
            Role::DocumentWeb,
            Role::ScrollPane,
            Role::Viewport,
            Role::InternalFrame,
        ] {
            assert!(
                !hit_accepts(HitRel::DirectParent, Some(bad as u32)),
                "{bad:?}"
            );
        }
        // a grandparent (the document, the toplevel) or another branch
        assert!(!hit_accepts(HitRel::Other, None));
        assert!(!hit_accepts(HitRel::Other, Some(Role::DocumentWeb as u32)));
    }

    #[test]
    fn a_hit_test_answer_that_is_the_direct_parent_needs_an_ordinary_container() {
        use atspi::Role;
        // a label or text leaf reported as its parent: a push button, a list item, a paragraph, a panel
        for ok in [
            Role::Button,
            Role::ListItem,
            Role::Paragraph,
            Role::Panel,
            Role::Link,
        ] {
            assert!(parent_answer_ok(ok as u32), "{ok:?}");
        }
        // the containers that merely hold the target
        for bad in [
            Role::Window,
            Role::Frame,
            Role::Dialog,
            Role::DocumentWeb,
            Role::DocumentFrame,
            Role::ScrollPane,
            Role::Viewport,
            Role::InternalFrame,
        ] {
            assert!(!parent_answer_ok(bad as u32), "{bad:?}");
        }
    }

    #[test]
    fn scrolling_ancestors_are_documents_panes_and_viewports() {
        assert!(is_clipping_role(atspi::Role::ScrollPane as u32));
        assert!(is_clipping_role(atspi::Role::DocumentWeb as u32));
        assert!(!is_clipping_role(atspi::Role::Button as u32));
        assert!(!is_clipping_role(atspi::Role::Frame as u32));
    }

    #[test]
    fn states_are_read_from_the_state_words_as_masks() {
        let mut words = vec![0u32, 0u32];
        assert!(!has_state(&words, atspi::State::Active));
        words[0] |= 1 << 1; // ATSPI_STATE_ACTIVE
        assert!(has_state(&words, atspi::State::Active));
        assert!(!has_state(&words, atspi::State::Showing));
        words[0] |= 1 << 25; // ATSPI_STATE_SHOWING
        assert!(has_state(&words, atspi::State::Showing));
        assert!(!has_state(&[], atspi::State::Active));
    }

    #[test]
    fn only_frames_windows_and_dialogs_are_toplevels() {
        assert!(is_toplevel_role(atspi::Role::Frame as u32));
        assert!(is_toplevel_role(atspi::Role::Dialog as u32));
        assert!(!is_toplevel_role(atspi::Role::Button as u32));
        assert!(!is_toplevel_role(atspi::Role::Application as u32));
    }

    #[test]
    fn gecko_negative_component_extents_fall_back_to_char_zero_without_showing() {
        let top = [r(0, 0, 800, 600)];
        // Gecko's visible text anchor: component extents -1 and no SHOWING state; the Text
        // interface gives a sane character rectangle at offset 0.
        let component = sane_rect(-1, -1, -1, -1);
        assert!(component.is_none());
        let text = sane_rect(100, 120, 30, 16);
        let picked = choose_target_rect(None, Some(false), component, text).unwrap();
        assert_eq!(picked.rect, r(100, 120, 30, 16));
        assert!(picked.fallback, "not SHOWING is a fail-closed fallback");
        let point = target_point(picked.rect, &top).unwrap();
        assert!((0.0..800.0).contains(&point.0) && (0.0..600.0).contains(&point.1));
        // A genuinely off-screen character rectangle is still clipped to nothing.
        let off = sane_rect(900, 120, 30, 16).unwrap();
        assert_eq!(target_point(off, &top), None);
        // Not SHOWING with no sane Text rectangle stays rejected, never guessed from a
        // parent or a negative component rectangle.
        assert!(matches!(
            choose_target_rect(None, Some(false), component, None),
            Err(BackendError::Protocol(_))
        ));
        // A showing node keeps component extents for a whole-node target and prefers text for
        // an explicit offset; a valid component rectangle is never replaced by a fallback.
        let component = sane_rect(10, 10, 40, 20);
        let text = sane_rect(100, 100, 8, 16);
        let normal = choose_target_rect(None, Some(true), component, text).unwrap();
        assert_eq!(
            normal,
            TargetRect {
                rect: r(10, 10, 40, 20),
                fallback: false,
            }
        );
        let offset = choose_target_rect(Some(0), Some(true), component, text).unwrap();
        assert_eq!(
            offset,
            TargetRect {
                rect: r(100, 100, 8, 16),
                fallback: false,
            }
        );
        // A showing node whose component extents are invalid falls back to char extents: still a
        // fallback and therefore verified by the closed hit test.
        let fallback = choose_target_rect(None, Some(true), None, text).unwrap();
        assert_eq!(
            fallback,
            TargetRect {
                rect: r(100, 100, 8, 16),
                fallback: true,
            }
        );
        // Missing SHOWING (a failed state read) may use the text rectangle, but only as a
        // fail-closed fallback.
        let unknown = choose_target_rect(None, None, None, text).unwrap();
        assert_eq!(
            unknown,
            TargetRect {
                rect: r(100, 100, 8, 16),
                fallback: true,
            }
        );
        // Unknown SHOWING with valid component extents is also unverified.
        let unknown_component = choose_target_rect(None, None, component, text).unwrap();
        assert_eq!(unknown_component.rect, r(10, 10, 40, 20));
        assert!(unknown_component.fallback);
    }

    #[derive(Default)]
    struct MockHit {
        at_point: std::collections::HashMap<String, Result<Option<(String, String)>, ()>>,
        parents: std::collections::HashMap<String, Result<Option<(String, String)>, ()>>,
        roles: std::collections::HashMap<String, u32>,
    }

    impl MockHit {
        fn answer(&mut self, path: &str, at: Option<&str>) {
            self.at_point.insert(
                path.to_owned(),
                Ok(at.map(|p| ("app".to_owned(), p.to_owned()))),
            );
        }

        fn error_at(&mut self, path: &str) {
            self.at_point.insert(path.to_owned(), Err(()));
        }

        fn parent(&mut self, path: &str, parent: Option<&str>) {
            self.parents.insert(
                path.to_owned(),
                Ok(parent.map(|p| ("app".to_owned(), p.to_owned()))),
            );
        }

        fn error_parent(&mut self, path: &str) {
            self.parents.insert(path.to_owned(), Err(()));
        }
    }

    fn mock_err() -> DbusError {
        DbusError::Zbus(zbus::Error::Failure("mock hit-test error".to_owned()))
    }

    impl HitCalls for MockHit {
        fn accessible_at_point<'a>(
            &'a self,
            path: &'a str,
            _x: i32,
            _y: i32,
            _dl: Deadline,
        ) -> BoxFuture<'a, Result<Option<(String, String)>, DbusError>> {
            let r = match self.at_point.get(path) {
                Some(Ok(v)) => Ok(v.clone()),
                Some(Err(())) | None => Err(mock_err()),
            };
            Box::pin(std::future::ready(r))
        }

        fn parent_ref<'a>(
            &'a self,
            path: &'a str,
            _dl: Deadline,
        ) -> BoxFuture<'a, Result<Option<(String, String)>, DbusError>> {
            let r = match self.parents.get(path) {
                Some(Ok(v)) => Ok(v.clone()),
                Some(Err(())) => Err(mock_err()),
                None => Ok(None),
            };
            Box::pin(std::future::ready(r))
        }

        fn role<'a>(
            &'a self,
            path: &'a str,
            _dl: Deadline,
        ) -> BoxFuture<'a, Result<u32, DbusError>> {
            let r = self.roles.get(path).copied().ok_or_else(mock_err);
            Box::pin(std::future::ready(r))
        }
    }

    fn map_parent(bus: &str, path: &str) -> Option<Arc<str>> {
        (bus == "app" && !path.is_empty()).then(|| Arc::from(path))
    }

    fn dl() -> Deadline {
        Deadline(Instant::now() + Duration::from_secs(1))
    }

    #[tokio::test]
    async fn a_fallback_hit_test_error_or_empty_answer_refuses_the_click() {
        let top: Arc<str> = Arc::from("/top");
        let start: Arc<str> = Arc::from("/start");
        // The app errors on GetAccessibleAtPoint: a fail-closed fallback must refuse.
        let mut hit = MockHit::default();
        hit.error_at("/top");
        assert!(
            !hit_test_ok(
                &hit,
                &top,
                &start,
                (10.0, 20.0),
                HitAim::Centre,
                HitPolicy::Primary { verified: true },
                dl(),
                &map_parent,
            )
            .await,
            "error on a fallback target must not click"
        );
        // The same unreadable answer for an ordinary explicit mouse command keeps the old open
        // verdict (the sink's pick remains the check).
        assert!(
            hit_test_ok(
                &hit,
                &top,
                &start,
                (10.0, 20.0),
                HitAim::Centre,
                HitPolicy::Primary { verified: false },
                dl(),
                &map_parent,
            )
            .await
        );
        // No hit at the toplevel (empty answer) also refuses a fallback.
        let mut hit = MockHit::default();
        hit.answer("/top", None);
        assert!(
            !hit_test_ok(
                &hit,
                &top,
                &start,
                (10.0, 20.0),
                HitAim::Centre,
                HitPolicy::Primary { verified: true },
                dl(),
                &map_parent,
            )
            .await
        );
        // A parent lookup error refuses too.
        let mut hit = MockHit::default();
        hit.answer("/top", Some("/other"));
        hit.error_parent("/other");
        assert!(
            !hit_test_ok(
                &hit,
                &top,
                &start,
                (10.0, 20.0),
                HitAim::Centre,
                HitPolicy::Primary { verified: true },
                dl(),
                &map_parent,
            )
            .await
        );
    }

    /// Probe7 overlay hazard: a tall message wrapper's visible centre lies under the floating
    /// composer. The locator must choose another verified point inside the target; when the
    /// overlay covers every candidate it refuses instead of clicking the overlay.
    struct OverlayHit {
        cover_from_y: i32,
    }

    impl HitCalls for OverlayHit {
        fn accessible_at_point<'a>(
            &'a self,
            path: &'a str,
            _x: i32,
            y: i32,
            _dl: Deadline,
        ) -> BoxFuture<'a, Result<Option<(String, String)>, DbusError>> {
            let r = if path != "/top" {
                Ok(None)
            } else if y >= self.cover_from_y {
                Ok(Some(("app".to_owned(), "/composer".to_owned())))
            } else {
                Ok(Some(("app".to_owned(), "/start".to_owned())))
            };
            Box::pin(std::future::ready(r))
        }

        fn parent_ref<'a>(
            &'a self,
            path: &'a str,
            _dl: Deadline,
        ) -> BoxFuture<'a, Result<Option<(String, String)>, DbusError>> {
            let r = match path {
                "/composer" | "/start" => Ok(Some(("app".to_owned(), "/top".to_owned()))),
                _ => Ok(None),
            };
            Box::pin(std::future::ready(r))
        }

        fn role<'a>(
            &'a self,
            _path: &'a str,
            _dl: Deadline,
        ) -> BoxFuture<'a, Result<u32, DbusError>> {
            Box::pin(std::future::ready(Ok(atspi::Role::Button as u32)))
        }
    }

    #[tokio::test]
    async fn an_overlay_covering_the_centre_chooses_an_exposed_point_or_refuses() {
        let top: Arc<str> = Arc::from("/top");
        let start: Arc<str> = Arc::from("/start");
        let target = r(100, 100, 300, 600);
        let clips = [r(0, 0, 500, 700)];
        // The visible centre is (250, 400), under the composer at y >= 300.
        let points = target_points(target, &clips, &Aim::Centre, None);
        assert_eq!(points.len(), 9);
        let hit = OverlayHit { cover_from_y: 300 };
        assert!(
            !hit_test_ok(
                &hit,
                &top,
                &start,
                points[0],
                HitAim::Centre,
                HitPolicy::Primary { verified: true },
                dl(),
                &map_parent,
            )
            .await,
            "the centre is covered"
        );
        let chosen = first_verified_point(
            &hit,
            &top,
            &start,
            &points,
            HitAim::Centre,
            true,
            dl(),
            &map_parent,
        )
        .await
        .expect("an exposed point inside the target");
        assert_ne!(chosen, points[0]);
        assert!(chosen.0 >= 100.0 && chosen.0 <= 400.0);
        assert!(chosen.1 >= 100.0 && chosen.1 <= 300.0, "chosen {chosen:?}");
        // If the overlay covers the whole target, no point verifies: fail closed.
        let hit = OverlayHit { cover_from_y: 0 };
        assert!(
            first_verified_point(
                &hit,
                &top,
                &start,
                &points,
                HitAim::Centre,
                true,
                dl(),
                &map_parent,
            )
            .await
            .is_none(),
            "a fully covered target is never clicked"
        );
    }

    /// MF-1: after the primary point is covered cleanly, a fallback sample whose hit test is
    /// unreadable must fail closed (never inherit the primary's legacy fail-open verdict).
    struct FallbackErrorHit;

    impl HitCalls for FallbackErrorHit {
        fn accessible_at_point<'a>(
            &'a self,
            path: &'a str,
            _x: i32,
            y: i32,
            _dl: Deadline,
        ) -> BoxFuture<'a, Result<Option<(String, String)>, DbusError>> {
            let r = if path != "/top" {
                Ok(None)
            } else if y >= 300 {
                Ok(Some(("app".to_owned(), "/composer".to_owned())))
            } else {
                Err(mock_err())
            };
            Box::pin(std::future::ready(r))
        }

        fn parent_ref<'a>(
            &'a self,
            path: &'a str,
            _dl: Deadline,
        ) -> BoxFuture<'a, Result<Option<(String, String)>, DbusError>> {
            let r = match path {
                "/composer" | "/start" => Ok(Some(("app".to_owned(), "/top".to_owned()))),
                _ => Ok(None),
            };
            Box::pin(std::future::ready(r))
        }

        fn role<'a>(
            &'a self,
            _path: &'a str,
            _dl: Deadline,
        ) -> BoxFuture<'a, Result<u32, DbusError>> {
            Box::pin(std::future::ready(Ok(atspi::Role::Panel as u32)))
        }
    }

    #[tokio::test]
    async fn a_fallback_sample_with_an_unreadable_hit_test_is_refused_after_a_covered_centre() {
        let top: Arc<str> = Arc::from("/top");
        let start: Arc<str> = Arc::from("/start");
        let target = r(100, 100, 300, 600);
        let clips = [r(0, 0, 500, 700)];
        let points = target_points(target, &clips, &Aim::Centre, None);
        assert!(
            first_verified_point(
                &FallbackErrorHit,
                &top,
                &start,
                &points,
                HitAim::Centre,
                false,
                dl(),
                &map_parent,
            )
            .await
            .is_none(),
            "MF-1: fallback candidates must fail closed even for a non-strict request"
        );
        // The primary point itself still keeps the legacy fail-open verdict for a non-strict
        // request when its own hit test cannot be read.
        assert_eq!(
            first_verified_point(
                &FallbackErrorHit,
                &top,
                &start,
                &[(200.0, 100.0)],
                HitAim::Centre,
                false,
                dl(),
                &map_parent,
            )
            .await,
            Some((200.0, 100.0)),
            "only the preferred point may fail open"
        );
    }

    /// MF-2 fixture shape: the target wrapper contains an interactive quote/button/link. A
    /// fallback sample landing on that child must be refused, and a non-interactive text leaf is
    /// still accepted.
    struct ChildHit {
        child_role: u32,
    }

    impl HitCalls for ChildHit {
        fn accessible_at_point<'a>(
            &'a self,
            path: &'a str,
            _x: i32,
            y: i32,
            _dl: Deadline,
        ) -> BoxFuture<'a, Result<Option<(String, String)>, DbusError>> {
            let r = if path != "/top" {
                Ok(None)
            } else if y >= 300 {
                Ok(Some(("app".to_owned(), "/composer".to_owned())))
            } else {
                Ok(Some(("app".to_owned(), "/child".to_owned())))
            };
            Box::pin(std::future::ready(r))
        }

        fn parent_ref<'a>(
            &'a self,
            path: &'a str,
            _dl: Deadline,
        ) -> BoxFuture<'a, Result<Option<(String, String)>, DbusError>> {
            let r = match path {
                "/composer" | "/start" => Ok(Some(("app".to_owned(), "/top".to_owned()))),
                "/child" => Ok(Some(("app".to_owned(), "/start".to_owned()))),
                _ => Ok(None),
            };
            Box::pin(std::future::ready(r))
        }

        fn role<'a>(
            &'a self,
            path: &'a str,
            _dl: Deadline,
        ) -> BoxFuture<'a, Result<u32, DbusError>> {
            let role = if path == "/child" {
                self.child_role
            } else {
                atspi::Role::Panel as u32
            };
            Box::pin(std::future::ready(Ok(role)))
        }
    }

    #[tokio::test]
    async fn fallback_samples_reject_interactive_descendants_and_direct_parents() {
        let top: Arc<str> = Arc::from("/top");
        let start: Arc<str> = Arc::from("/start");
        let target = r(100, 100, 300, 600);
        let clips = [r(0, 0, 500, 700)];
        let points = target_points(target, &clips, &Aim::Centre, None);
        for role in [
            atspi::Role::Button,
            atspi::Role::Link,
            atspi::Role::Section,
            atspi::Role::BlockQuote,
            atspi::Role::CheckBox,
            atspi::Role::RadioButton,
            atspi::Role::MenuItem,
            atspi::Role::CheckMenuItem,
            atspi::Role::RadioMenuItem,
            atspi::Role::ComboBox,
            atspi::Role::PageTab,
            atspi::Role::Slider,
            atspi::Role::Entry,
            atspi::Role::ToggleButton,
            atspi::Role::PushButtonMenu,
            atspi::Role::Embedded,
            atspi::Role::Unknown,
        ] {
            let hit = ChildHit {
                child_role: role as u32,
            };
            assert!(
                first_verified_point(
                    &hit,
                    &top,
                    &start,
                    &points,
                    HitAim::Centre,
                    false,
                    dl(),
                    &map_parent,
                )
                .await
                .is_none(),
                "MF-2: fallback must not click a {role:?} descendant"
            );
        }
        let text = ChildHit {
            child_role: atspi::Role::Static as u32,
        };
        let chosen = first_verified_point(
            &text,
            &top,
            &start,
            &points,
            HitAim::Centre,
            false,
            dl(),
            &map_parent,
        )
        .await
        .expect("a non-interactive text descendant is safe");
        assert_ne!(chosen, points[0]);
        // Direct-parent acceptance is only for the primary point, never for fallback samples.
        let mut hit = MockHit::default();
        hit.answer("/top", Some("/container"));
        hit.answer("/container", None);
        hit.parent("/container", Some("/top"));
        hit.parent("/start", Some("/container"));
        hit.roles
            .insert("/container".to_owned(), atspi::Role::Panel as u32);
        assert!(
            hit_test_ok(
                &hit,
                &top,
                &start,
                (10.0, 20.0),
                HitAim::Centre,
                HitPolicy::Primary { verified: true },
                dl(),
                &map_parent,
            )
            .await
        );
        assert!(
            !hit_test_ok(
                &hit,
                &top,
                &start,
                (10.0, 20.0),
                HitAim::Centre,
                HitPolicy::Fallback,
                dl(),
                &map_parent,
            )
            .await,
            "MF-2: a fallback sample must not accept the direct parent"
        );
    }

    #[tokio::test]
    async fn a_stale_text_rect_answering_another_node_or_a_container_is_refused() {
        let top: Arc<str> = Arc::from("/top");
        let start: Arc<str> = Arc::from("/start");
        // The app answers an unrelated branch: stale/mismapped char extents.
        let mut hit = MockHit::default();
        hit.answer("/top", Some("/other"));
        hit.parent("/other", Some("/top"));
        hit.parent("/start", Some("/container"));
        hit.answer("/other", None);
        assert!(
            !hit_test_ok(
                &hit,
                &top,
                &start,
                (10.0, 20.0),
                HitAim::Centre,
                HitPolicy::Primary { verified: true },
                dl(),
                &map_parent,
            )
            .await,
            "another branch must refuse the click"
        );
        // It points at the target's ordinary direct parent (a label/text leaf reported as its
        // parent): the verified fallback is accepted.
        let mut hit = MockHit::default();
        hit.answer("/top", Some("/container"));
        hit.answer("/container", None);
        hit.parent("/container", Some("/top"));
        hit.parent("/start", Some("/container"));
        hit.roles
            .insert("/container".to_owned(), atspi::Role::Button as u32);
        assert!(
            hit_test_ok(
                &hit,
                &top,
                &start,
                (10.0, 20.0),
                HitAim::Centre,
                HitPolicy::Primary { verified: true },
                dl(),
                &map_parent,
            )
            .await,
            "an ordinary container parent confirms the fallback"
        );
        // It points at the target itself: accepted, so a safe Gecko/Telegram link fallback works.
        let mut hit = MockHit::default();
        hit.answer("/top", Some("/start"));
        hit.parent("/start", Some("/container"));
        hit.answer("/start", None);
        assert!(
            hit_test_ok(
                &hit,
                &top,
                &start,
                (10.0, 20.0),
                HitAim::Centre,
                HitPolicy::Primary { verified: true },
                dl(),
                &map_parent,
            )
            .await,
            "the target itself verifies the fallback"
        );
        // A window/document container is not an ordinary parent: refused.
        let mut hit = MockHit::default();
        hit.answer("/top", Some("/container"));
        hit.answer("/container", None);
        hit.parent("/container", Some("/top"));
        hit.parent("/start", Some("/container"));
        hit.roles
            .insert("/container".to_owned(), atspi::Role::DocumentWeb as u32);
        assert!(
            !hit_test_ok(
                &hit,
                &top,
                &start,
                (10.0, 20.0),
                HitAim::Centre,
                HitPolicy::Primary { verified: true },
                dl(),
                &map_parent,
            )
            .await
        );
    }
    #[test]
    fn outside_aim_samples_stay_outside_the_excluded_rectangle() {
        let clips = [r(0, 0, 500, 400)];
        let row = r(100, 100, 200, 60);
        let bubble = r(150, 110, 100, 30);
        let points = target_points(
            row,
            &clips,
            &Aim::Outside(Arc::from("/bubble")),
            Some(bubble),
        );
        assert!(!points.is_empty());
        for (x, y) in points {
            assert!(
                x < 150.0 || x > 250.0 || y < 110.0 || y > 140.0,
                "sample ({x}, {y}) lies inside the excluded bubble"
            );
        }
    }

    /// MF-2 fixture shape: the Telegram `.message-content-wrapper` target is covered over its
    /// lower part by the floating composer; its exposed upper samples hit a sender link, an
    /// embedded message and an inline button. None of those may run a child action; only when
    /// an exposed sample hits plain text may the locator choose it.
    struct TelegramWrapperHit {
        static_right: bool,
    }

    impl HitCalls for TelegramWrapperHit {
        fn accessible_at_point<'a>(
            &'a self,
            path: &'a str,
            x: i32,
            y: i32,
            _dl: Deadline,
        ) -> BoxFuture<'a, Result<Option<(String, String)>, DbusError>> {
            let child = if path != "/top" {
                None
            } else if y >= 300 {
                Some("/composer")
            } else if x < 200 {
                Some("/embedded")
            } else if x > 300 {
                Some(if self.static_right {
                    "/static"
                } else {
                    "/inline-button"
                })
            } else {
                Some("/sender-link")
            };
            let r = Ok(child.map(|c| ("app".to_owned(), c.to_owned())));
            Box::pin(std::future::ready(r))
        }

        fn parent_ref<'a>(
            &'a self,
            path: &'a str,
            _dl: Deadline,
        ) -> BoxFuture<'a, Result<Option<(String, String)>, DbusError>> {
            let parent = match path {
                "/composer" | "/start" => Some("/top"),
                "/sender-link" | "/embedded" | "/inline-button" | "/static" => Some("/start"),
                _ => None,
            };
            let r = Ok(parent.map(|p| ("app".to_owned(), p.to_owned())));
            Box::pin(std::future::ready(r))
        }

        fn role<'a>(
            &'a self,
            path: &'a str,
            _dl: Deadline,
        ) -> BoxFuture<'a, Result<u32, DbusError>> {
            let role = match path {
                "/composer" | "/inline-button" => atspi::Role::Button as u32,
                "/sender-link" => atspi::Role::Link as u32,
                "/embedded" => atspi::Role::Embedded as u32,
                "/static" => atspi::Role::Static as u32,
                _ => atspi::Role::Panel as u32,
            };
            Box::pin(std::future::ready(Ok(role)))
        }
    }

    #[tokio::test]
    async fn telegram_wrapper_edge_samples_never_click_interactive_children() {
        let top: Arc<str> = Arc::from("/top");
        let start: Arc<str> = Arc::from("/start");
        let target = r(100, 100, 300, 600);
        let clips = [r(0, 0, 500, 700)];
        let points = target_points(target, &clips, &Aim::Centre, None);
        assert!(
            first_verified_point(
                &TelegramWrapperHit {
                    static_right: false
                },
                &top,
                &start,
                &points,
                HitAim::Centre,
                false,
                dl(),
                &map_parent,
            )
            .await
            .is_none(),
            "link/embedded/inline-button exposed samples must all fail closed"
        );
        let chosen = first_verified_point(
            &TelegramWrapperHit { static_right: true },
            &top,
            &start,
            &points,
            HitAim::Centre,
            false,
            dl(),
            &map_parent,
        )
        .await
        .expect("the plain-text exposed sample is safe");
        assert_ne!(chosen, points[0]);
        assert!(chosen.0 > 300.0 && chosen.1 < 300.0, "chosen {chosen:?}");
    }
}

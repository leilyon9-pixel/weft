//! Where the canvas's connecting lines run, in canvas coordinates. Drawing, hit
//! testing and the overview bounds all use these points.

use eframe::egui::{Pos2, Rect, Vec2, pos2, vec2};

/// How far from its cards a channel has to stay free of others.
const DROP: f32 = 12.;
/// The least room between two cards for a direct curve.
const CURVE_ROOM: f32 = 16.;
/// The narrowest gap between two cards a channel is put through.
const GAP: f32 = 24.;
/// Between a channel and any card beside it.
const CLEAR: f32 = 10.;
/// Between neighbouring channels.
const SPACING: f32 = 16.;
/// Between the outermost card of a pair and the channel outside it.
const OUTSIDE: f32 = 22.;
/// Between the ends of lines on the same edge of a card, if there is room.
const PORT_SPACING: f32 = 28.;
/// Between a card's corner and the outermost end on its edge.
const CORNER: f32 = 10.;
/// How far from its card the innermost line bends into a channel, and the
/// least any bends. Each further out bends `BEND_STEP` closer.
const BEND: f32 = 46.;
const BEND_MIN: f32 = 8.;
const BEND_STEP: f32 = 14.;
/// How far a line that turns back on itself goes past its card first. Each
/// further out goes `BEND_STEP` further.
const TURN: f32 = 16.;
const SAMPLES: usize = 32;

/// A connection between two cards, by index.
#[derive(Clone, Copy)]
pub(super) struct Wire {
    pub from: usize,
    pub to: usize,
    pub back: bool,
    /// On to the next item of a list.
    pub next: bool,
}

pub(super) struct Route {
    /// From the bottom of the source to the top of the target.
    pub points: Vec<Pos2>,
    /// Where the vertical part runs, unless the line is a direct curve.
    #[cfg(test)]
    pub channel: Option<f32>,
}

struct Channel {
    x: f32,
    top: f32,
    bottom: f32,
}

/// One end of a wire: where it meets its card.
#[derive(Clone, Copy)]
struct End {
    port: Pos2,
    /// How far it goes from the card before it has reached its channel.
    reach: f32,
}

/// A direct curve to a target below, unless a third card is in the way;
/// otherwise a curve out to a vertical channel no card stands in and back into
/// the target from above. Channels take the gap between the two cards, or the
/// outside of the pair: data and next items on the left, returns on the right.
/// Lines meeting a card share an edge but not a port, and bend at different
/// distances from it, so that no two run along each other.
pub(super) fn routes(cards: &[Rect], wires: &[Wire]) -> Vec<Route> {
    // Short spans first, so that they get the inner channels.
    let mut order: Vec<usize> = (0..wires.len()).collect();
    let span = |i: usize| (cards[wires[i].to].top() - cards[wires[i].from].bottom()).abs();
    order.sort_by(|&a, &b| span(a).total_cmp(&span(b)));
    let mut taken = Vec::new();
    let mut channels: Vec<Option<f32>> = vec![None; wires.len()];
    for &i in &order {
        let (source, target) = (cards[wires[i].from], cards[wires[i].to]);
        let below = target.top() - source.bottom() >= CURVE_ROOM;
        let middle = curve(source.center_bottom(), target.center_top());
        if !below || crosses(&middle, cards, wires[i]) {
            channels[i] = Some(channel(cards, wires[i], &mut taken));
        }
    }
    loop {
        let ends = ends(cards, wires, &channels, &order);
        // Moving a port can put a card in the way of a direct curve.
        let blocked = order.iter().copied().find(|&i| {
            let [start, end] = ends[i];
            channels[i].is_none() && crosses(&curve(start.port, end.port), cards, wires[i])
        });
        if let Some(i) = blocked {
            channels[i] = Some(channel(cards, wires[i], &mut taken));
            continue;
        }
        return wires
            .iter()
            .zip(ends)
            .zip(&channels)
            .map(|((&wire, [start, end]), &x)| Route {
                points: match x {
                    Some(x) => around(cards, wire, start, end, x),
                    None => curve(start.port, end.port),
                },
                #[cfg(test)]
                channel: x,
            })
            .collect();
    }
}

fn channel(cards: &[Rect], wire: Wire, taken: &mut Vec<Channel>) -> f32 {
    let (source, target) = (cards[wire.from], cards[wire.to]);
    let (y1, y2) = (source.bottom() + DROP, target.top() - DROP);
    let (top, bottom) = (y1.min(y2), y1.max(y2));
    let free = |x: f32| {
        !cards.iter().any(|card| {
            x > card.left() - CLEAR
                && x < card.right() + CLEAR
                && card.top() < bottom
                && card.bottom() > top
        }) && !taken.iter().any(|other: &Channel| {
            (x - other.x).abs() < SPACING - 0.5 && other.top < bottom && other.bottom > top
        })
    };
    let between = [(source, target), (target, source)]
        .into_iter()
        .find(|(left, right)| right.left() - left.right() >= GAP)
        .map(|(left, right)| (left.right() + right.left()) * 0.5)
        .filter(|&x| free(x));
    let x = between.unwrap_or_else(|| {
        let (mut x, step) = if wire.back {
            (source.right().max(target.right()) + OUTSIDE, SPACING)
        } else {
            (source.left().min(target.left()) - OUTSIDE, -SPACING)
        };
        while !free(x) {
            x += step;
        }
        x
    });
    taken.push(Channel { x, top, bottom });
    x
}

/// Whether a line turns back on itself at its ends to get to its channel.
fn turns(cards: &[Rect], wire: Wire) -> bool {
    cards[wire.to].top() < cards[wire.from].bottom()
}

/// Where each wire leaves its source and enters its target. Along an edge the
/// lines heading left come first, then the direct ones, then those heading
/// right. A line bending sideways takes a port further out the further its
/// channel is; one turning back takes a port further in, to pass over the
/// others.
fn ends(
    cards: &[Rect],
    wires: &[Wire],
    channels: &[Option<f32>],
    order: &[usize],
) -> Vec<[End; 2]> {
    let unset = End {
        port: Pos2::ZERO,
        reach: 0.,
    };
    let mut ends = vec![[unset; 2]; wires.len()];
    for (card, rect) in cards.iter().enumerate() {
        for side in 0..2 {
            let y = if side == 0 { rect.bottom() } else { rect.top() };
            let here = |i: usize| card == if side == 0 { wires[i].from } else { wires[i].to };
            let other = |i: usize| {
                let w = wires[i];
                cards[if side == 0 { w.to } else { w.from }].center().x
            };
            let mut direct: Vec<usize> = order
                .iter()
                .copied()
                .filter(|&i| here(i) && channels[i].is_none())
                .collect();
            direct.sort_by(|&a, &b| other(a).total_cmp(&other(b)));
            // Inner channels first.
            let heading = |left: bool| {
                let mut found: Vec<(usize, f32)> = order
                    .iter()
                    .copied()
                    .filter(|&i| here(i))
                    .filter_map(|i| Some((i, channels[i]? - rect.center().x)))
                    .filter(|&(_, x)| (x < 0.) == left)
                    .collect();
                found.sort_by(|a, b| a.1.abs().total_cmp(&b.1.abs()));
                found
            };
            let [left, right] = [heading(true), heading(false)];
            let middle = direct.len().saturating_sub(1) as f32 / 2.;
            let most = middle + left.len().max(right.len()) as f32;
            let step = PORT_SPACING.min((rect.width() / 2. - CORNER) / most.max(1.));
            let mut put = |i: usize, x: f32, reach: f32| {
                ends[i][side] = End {
                    port: pos2(rect.center().x + x, y),
                    reach,
                };
            };
            for (k, &i) in direct.iter().enumerate() {
                put(i, (k as f32 - middle) * step, 0.);
            }
            for (sign, group) in [(-1., left), (1., right)] {
                for (rank, &(i, _)) in group.iter().enumerate() {
                    let back = turns(cards, wires[i]);
                    let place = if back { group.len() - 1 - rank } else { rank };
                    let reach = if back {
                        TURN + rank as f32 * BEND_STEP
                    } else {
                        (BEND - rank as f32 * BEND_STEP).max(BEND_MIN)
                    };
                    let from_middle = (middle + place as f32 + 1.) * step;
                    put(i, sign * from_middle, reach);
                }
            }
        }
    }
    ends
}

/// The part of a routed line between a port and its channel. `out` is down for
/// a source and up for a target.
fn bend(end: End, out: f32, x: f32, back: bool) -> Vec<Pos2> {
    let start = end.port;
    let away = |by: f32| vec2(0., out * by);
    let across = pos2(x, start.y);
    if back {
        // Three quarters of the control points' distance is how far it goes.
        let deep = away(end.reach * 4. / 3.);
        bezier([start, start + deep, across + deep, across])
    } else {
        let half = away(end.reach / 2.);
        let into = across + away(end.reach);
        bezier([start, start + half, across + half, into])
    }
}

/// Out to the channel at `x` and back, bending no further from either card than
/// keeps clear of the others.
fn around(cards: &[Rect], wire: Wire, start: End, end: End, x: f32) -> Vec<Pos2> {
    let back = turns(cards, wire);
    let room = (end.port.y - start.port.y) / 2.;
    let fit = |mut at: End, out: f32| {
        if !back {
            at.reach = at.reach.min(room);
        }
        loop {
            let points = bend(at, out, x, back);
            if at.reach <= BEND_MIN || !crosses(&points, cards, wire) {
                return points;
            }
            at.reach = (at.reach - 4.).max(BEND_MIN);
        }
    };
    let mut points = fit(start, 1.);
    points.extend(fit(end, -1.).into_iter().rev());
    points
}

/// Whether a line runs into a card, its own two included.
fn crosses(points: &[Pos2], cards: &[Rect], wire: Wire) -> bool {
    cards.iter().enumerate().any(|(i, card)| {
        let own = i == wire.from || i == wire.to;
        let card = card.expand(if own { -1. } else { 2. });
        points
            .windows(2)
            .any(|s| card.intersects(Rect::from_two_pos(s[0], s[1])))
    })
}

/// A soft S between a bottom port and a top port, as the points it is drawn by.
fn curve(start: Pos2, end: Pos2) -> Vec<Pos2> {
    let reach = vec2(0., (end.y - start.y) / 2.);
    bezier([start, start + reach, end - reach, end])
}

fn bezier(control: [Pos2; 4]) -> Vec<Pos2> {
    (0..=SAMPLES)
        .map(|i| {
            let t = i as f32 / SAMPLES as f32;
            let u = 1. - t;
            let weights = [u * u * u, 3. * u * u * t, 3. * u * t * t, t * t * t];
            let sum = control
                .iter()
                .zip(weights)
                .fold(Vec2::ZERO, |sum, (p, w)| sum + p.to_vec2() * w);
            sum.to_pos2()
        })
        .collect()
}

/// The point a `fraction` of the way along a line.
pub(super) fn along(points: &[Pos2], fraction: f32) -> Pos2 {
    let length: f32 = points.windows(2).map(|s| s[0].distance(s[1])).sum();
    let mut left = length * fraction;
    for s in points.windows(2) {
        let step = s[0].distance(s[1]);
        if left <= step && step > 0. {
            return s[0] + (s[1] - s[0]) * (left / step);
        }
        left -= step;
    }
    points.last().copied().unwrap_or_default()
}

pub(super) fn distance(point: Pos2, points: &[Pos2]) -> f32 {
    points
        .windows(2)
        .map(|s| {
            let line = s[1] - s[0];
            let t = if line.length_sq() <= 1e-6 {
                0.
            } else {
                ((point - s[0]).dot(line) / line.length_sq()).clamp(0., 1.)
            };
            point.distance(s[0] + line * t)
        })
        .fold(f32::INFINITY, f32::min)
}

#[cfg(test)]
mod tests {
    use super::*;
    use super::super::design::CARD;

    fn card(x: f32, y: f32) -> Rect {
        Rect::from_min_size(pos2(x, y), CARD)
    }

    fn wire(from: usize, to: usize, back: bool) -> Wire {
        Wire { from, to, back, next: false }
    }

    /// No line passes through a card.
    fn assert_clear(cards: &[Rect], routes: &[Route]) {
        for route in routes {
            for s in route.points.windows(2) {
                let part = Rect::from_two_pos(s[0], s[1]);
                assert!(cards.iter().all(|c| !c.shrink(1.).intersects(part)), "{part:?}");
            }
        }
    }

    /// Points a pixel apart along a line.
    fn dense(points: &[Pos2]) -> Vec<Pos2> {
        let length: f32 = points.windows(2).map(|s| s[0].distance(s[1])).sum();
        (0..=length as usize)
            .map(|i| along(points, i as f32 / length))
            .collect()
    }

    /// No two lines run along each other: they may cross, but not stay close.
    fn assert_apart(routes: &[Route]) {
        for (i, a) in routes.iter().enumerate() {
            for (j, b) in routes.iter().enumerate() {
                let mut run = 0;
                for point in dense(&a.points) {
                    run = if i != j && distance(point, &b.points) < 3. {
                        run + 1
                    } else {
                        0
                    };
                    assert!(run < 16, "{i} {j} {point:?}");
                }
            }
        }
    }

    #[test]
    fn a_target_below_is_reached_directly_unless_a_card_is_between() {
        let cards = [card(0., 0.), card(0., 86.), card(0., 172.)];
        let found = routes(&cards, &[wire(0, 1, false), wire(0, 2, false)]);
        assert!(found[0].channel.is_none());
        assert_eq!(found[0].points.len(), SAMPLES + 1);
        assert_eq!(found[0].points[0], cards[0].center_bottom());
        assert_eq!(*found[0].points.last().unwrap(), cards[1].center_top());
        assert!(found[1].channel.unwrap() < 0.);
        assert!(found[1].points[0].x < found[0].points[0].x);
        assert_clear(&cards, &found);
    }

    /// Five steps in a column, the first feeding all the others and returned to
    /// by three of them.
    #[test]
    fn a_crowded_column_has_only_curves_that_stay_clear_and_apart() {
        let cards: Vec<_> = (0..5).map(|i| card(0., i as f32 * 86.)).collect();
        let mut wires: Vec<_> = [(0, 1), (0, 2), (0, 3), (0, 4), (1, 2), (1, 3), (2, 3), (3, 4)]
            .map(|(from, to)| wire(from, to, false))
            .into();
        wires.extend([1, 2, 3].map(|from| wire(from, 0, true)));
        let found = routes(&cards, &wires);
        assert_clear(&cards, &found);
        assert_apart(&found);
        for route in &found {
            // No corners: the direction never jumps.
            for p in route.points.windows(3) {
                let [a, b] = [p[1] - p[0], p[2] - p[1]];
                if a.length() > 0.5 && b.length() > 0.5 {
                    assert!(a.normalized().dot(b.normalized()) > 0.7, "{p:?}");
                }
            }
        }
    }

    #[test]
    fn targets_beside_above_or_overlapping_get_a_clear_channel() {
        for (second, between) in [
            (card(300., 0.), true),
            (card(300., -200.), true),
            (card(0., -200.), false),
            (card(40., 20.), false),
            (card(205., 0.), false),
        ] {
            let cards = [card(0., 0.), second];
            let found = routes(&cards, &[wire(0, 1, false), wire(0, 1, true)]);
            let [data, back] = [&found[0], &found[1]].map(|r| r.channel.unwrap());
            assert!((data - back).abs() >= SPACING - 0.5, "{data} {back}");
            let inside = |x: f32| x > cards[0].right() && x < second.left();
            assert_eq!(inside(data), between, "{second:?} {data}");
            if !between {
                assert!(data < cards[0].left().min(second.left()));
                assert!(back > cards[0].right().max(second.right()));
            }
            // Cards on top of each other leave no way to stay outside them.
            if !cards[0].intersects(second) {
                assert_clear(&cards, &found);
            }
        }
    }

    #[test]
    fn a_channel_moves_out_past_cards_and_other_channels() {
        // The third card stands where the channel would go.
        let cards = [card(0., 300.), card(0., 0.), card(150., 150.)];
        let back = wire(0, 1, true);
        let found = routes(&cards, &[back, back, back]);
        let mut xs: Vec<_> = found.iter().map(|r| r.channel.unwrap()).collect();
        assert!(xs.iter().all(|&x| x > cards[2].right()), "{xs:?}");
        xs.sort_by(f32::total_cmp);
        assert!(xs.windows(2).all(|p| p[1] - p[0] >= SPACING - 0.5), "{xs:?}");
    }

    #[test]
    fn points_along_and_distance_follow_the_line() {
        let line = [pos2(0., 0.), pos2(10., 0.), pos2(10., 30.)];
        assert_eq!(along(&line, 0.5), pos2(10., 10.));
        assert_eq!(along(&line, 1.), pos2(10., 30.));
        assert_eq!(distance(pos2(13., 15.), &line), 3.);
    }
}

//! Where the canvas's connecting lines run, in canvas coordinates. Drawing, hit
//! testing and the overview bounds all use these points.

use eframe::egui::{Pos2, Rect, Vec2, pos2, vec2};

/// How far a routed line drops below its source and enters its target from above.
const DROP: f32 = 12.;
/// The least room between two cards for a direct curve.
const CURVE_ROOM: f32 = 16.;
/// The narrowest gap between two cards a channel is put through.
const GAP: f32 = 24.;
/// Between a channel and any card beside it.
const CLEAR: f32 = 10.;
/// Between neighbouring channels.
const SPACING: f32 = 13.;
/// Between the outermost card of a pair and the channel outside it.
const OUTSIDE: f32 = 22.;
/// How far right of a card's middle its return edges leave and enter, as a part
/// of its width.
const BACK_SHIFT: f32 = 0.27;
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

/// A direct curve to a target below, unless a third card is in the way;
/// otherwise down, across to a vertical channel no card stands in, and into the
/// target from above. Channels take the gap between the two cards, or the
/// outside of the pair: data and next items on the left, returns on the right.
pub(super) fn routes(cards: &[Rect], wires: &[Wire]) -> Vec<Route> {
    // Short spans first, so that they get the inner channels.
    let mut order: Vec<usize> = (0..wires.len()).collect();
    let span = |i: usize| (cards[wires[i].to].top() - cards[wires[i].from].bottom()).abs();
    order.sort_by(|&a, &b| span(a).total_cmp(&span(b)));
    let mut taken = Vec::new();
    let mut routes: Vec<Option<Route>> = wires.iter().map(|_| None).collect();
    for i in order {
        routes[i] = Some(route(cards, wires[i], &mut taken));
    }
    routes.into_iter().flatten().collect()
}

fn route(cards: &[Rect], wire: Wire, taken: &mut Vec<Channel>) -> Route {
    let (source, target) = (cards[wire.from], cards[wire.to]);
    let shift = |card: Rect| {
        if wire.back {
            vec2(card.width() * BACK_SHIFT, 0.)
        } else if wire.next {
            vec2(-card.width() * BACK_SHIFT, 0.)
        } else {
            Vec2::ZERO
        }
    };
    let start = source.center_bottom() + shift(source);
    let end = target.center_top() + shift(target);
    if target.top() - source.bottom() >= CURVE_ROOM {
        let points = curve(start, end);
        let crossed = cards.iter().enumerate().any(|(i, card)| {
            i != wire.from
                && i != wire.to
                && points
                    .windows(2)
                    .any(|s| card.expand(2.).intersects(Rect::from_two_pos(s[0], s[1])))
        });
        if !crossed {
            return Route {
                points,
                #[cfg(test)]
                channel: None,
            };
        }
    }
    let (y1, y2) = (start.y + DROP, end.y - DROP);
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
    Route {
        points: vec![
            start,
            pos2(start.x, y1),
            pos2(x, y1),
            pos2(x, y2),
            pos2(end.x, y2),
            end,
        ],
        #[cfg(test)]
        channel: Some(x),
    }
}

/// A soft S between a bottom port and a top port, as the points it is drawn by.
fn curve(start: Pos2, end: Pos2) -> Vec<Pos2> {
    let reach = vec2(0., (end.y - start.y) / 2.);
    let control = [start, start + reach, end - reach, end];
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

    /// No vertical part of a routed line passes through a card.
    fn assert_clear(cards: &[Rect], routes: &[Route]) {
        for route in routes.iter().filter(|r| r.channel.is_some()) {
            let [a, b] = [route.points[2], route.points[3]];
            assert_eq!(a.x, b.x);
            let part = Rect::from_two_pos(a, b);
            assert!(cards.iter().all(|c| !c.intersects(part)), "{part:?}");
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
        assert_clear(&cards, &found);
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
            assert_clear(&cards, &found);
            let [data, back] = [&found[0], &found[1]].map(|r| r.channel.unwrap());
            assert!((data - back).abs() >= SPACING - 0.5, "{data} {back}");
            let inside = |x: f32| x > cards[0].right() && x < second.left();
            assert_eq!(inside(data), between, "{second:?} {data}");
            if !between {
                assert!(data < cards[0].left().min(second.left()));
                assert!(back > cards[0].right().max(second.right()));
            }
            for route in &found {
                assert_eq!(route.points[1].y, route.points[0].y + DROP);
                assert_eq!(route.points[4].y, route.points[5].y - DROP);
            }
        }
    }

    #[test]
    fn a_channel_moves_out_past_cards_and_other_channels() {
        // The third card stands where the channel would go.
        let cards = [card(0., 300.), card(0., 0.), card(150., 150.)];
        let back = wire(0, 1, true);
        let found = routes(&cards, &[back, back, back]);
        assert_clear(&cards, &found);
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

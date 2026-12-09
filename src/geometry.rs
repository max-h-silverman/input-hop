#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Rect(pub f64, pub f64, pub f64, pub f64);

#[derive(Clone, Debug, PartialEq)]
pub struct Display(pub String, pub Rect);

const REARM_DISTANCE: f64 = 16.0;

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Edge {
    side: usize,
    line: f64,
    min: f64,
    max: f64,
}

impl Edge {
    pub fn select<'a>(
        displays: &'a [Display],
        side: usize,
        monitor: Option<&str>,
    ) -> Option<(&'a str, Self)> {
        let horizontal = side >= 2;
        let positive = !side.is_multiple_of(2);
        let coords = |r: Rect| {
            if horizontal {
                (r.1, r.3, r.0, r.2)
            } else {
                (r.0, r.2, r.1, r.3)
            }
        };
        let outer = |r| {
            let (base, extent, _, _) = coords(r);
            if positive { base + extent } else { base }
        };
        let selected = if let Some(id) = monitor {
            displays.iter().find(|display| display.0 == id)?
        } else {
            displays.iter().max_by(|a, b| {
                let direction = if positive { 1.0 } else { -1.0 };
                (outer(a.1) * direction).total_cmp(&(outer(b.1) * direction))
            })?
        };
        let border = outer(selected.1);
        let (_, _, min, length) = coords(selected.1);
        let mut exposed = vec![(min, min + length)];
        for other in displays.iter().filter(|other| other.0 != selected.0) {
            let (normal, depth, start, width) = coords(other.1);
            let covers = if positive {
                normal <= border && normal + depth > border
            } else {
                normal < border && normal + depth >= border
            };
            if covers {
                let end = start + width;
                exposed = exposed
                    .into_iter()
                    .flat_map(|(low, high)| {
                        [(low, high.min(start)), (low.max(end), high)]
                            .into_iter()
                            .filter(|(a, b)| b > a)
                    })
                    .collect();
            }
        }
        let (min, end) = exposed
            .into_iter()
            .max_by(|(a, b), (c, d)| (b - a).total_cmp(&(d - c)))?;
        let line = if positive { border - 1.0 } else { border };
        Some((
            &selected.0,
            Self {
                side,
                line,
                min,
                max: end - 1.0,
            },
        ))
    }
    fn outward(self, dx: i32, dy: i32) -> i64 {
        let delta = i64::from(if self.side < 2 { dx } else { dy });
        if self.side.is_multiple_of(2) {
            -delta
        } else {
            delta
        }
    }
    pub fn crossing(self, x: f64, y: f64, dx: i32, dy: i32) -> Option<f64> {
        let along = if self.side < 2 { y } else { x };
        (self.outward(dx, dy) > 0 && self.at_boundary(x, y))
            .then(|| (along - self.min) / (self.max - self.min).max(1.0))
    }
    pub fn at_boundary(self, x: f64, y: f64) -> bool {
        let (normal, along) = if self.side < 2 { (x, y) } else { (y, x) };
        (normal - self.line).abs() <= 1.0 && (self.min..=self.max).contains(&along)
    }
    pub fn near_boundary(self, x: f64, y: f64) -> bool {
        let (normal, along) = if self.side < 2 { (x, y) } else { (y, x) };
        (normal - self.line).abs() <= 4.0 && (self.min..=self.max).contains(&along)
    }
    pub fn rearmed(self, x: f64, y: f64) -> bool {
        let normal = if self.side < 2 { x } else { y };
        let inside = if self.side.is_multiple_of(2) {
            normal - self.line
        } else {
            self.line - normal
        };
        inside >= REARM_DISTANCE
    }
    pub fn entry(self, fraction: f64) -> (f64, f64) {
        self.point_inside(fraction, 3.0)
    }
    pub fn return_point(self, fraction: f64) -> (f64, f64) {
        self.point_inside(fraction, REARM_DISTANCE)
    }
    fn point_inside(self, fraction: f64, inset: f64) -> (f64, f64) {
        let normal = if self.side.is_multiple_of(2) {
            self.line + inset
        } else {
            self.line - inset
        };
        let along = self.min + fraction.clamp(0.0, 1.0) * (self.max - self.min);
        if self.side < 2 {
            (normal, along)
        } else {
            (along, normal)
        }
    }
}

#[derive(Default)]
pub struct ReturnGate {
    armed: bool,
}
impl ReturnGate {
    pub fn observe(
        &mut self,
        edge: Edge,
        (x, y): (f64, f64),
        (dx, dy): (i32, i32),
        held: bool,
    ) -> Option<f64> {
        self.armed |= edge.rearmed(x, y);
        if self.armed && !held {
            return edge.crossing(x, y, dx, dy);
        }
        None
    }
}

// Windows maps a 16-bit absolute mouse coordinate onto the virtual desktop.
pub fn windows_mouse_coordinate(pixel: i32, origin: i32, extent: i32) -> Option<i32> {
    let extent = u64::try_from(extent).ok()?;
    if extent == 0 {
        return None;
    }
    let offset = (i64::from(pixel) - i64::from(origin)).clamp(0, extent as i64 - 1) as u64;
    Some((offset * 65_536).div_ceil(extent).min(65_535) as i32)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn windows_absolute_mouse_coordinates_preserve_virtual_desktop_pixels() {
        for (origin, extent) in [(-1920, 4480), (0, 1920), (-1440, 1440), (0, 1)] {
            for offset in 0..extent {
                let value = windows_mouse_coordinate(origin + offset, origin, extent).unwrap();
                assert_eq!(value * extent / 65_536, offset);
            }
            assert_eq!(
                windows_mouse_coordinate(origin - 1, origin, extent),
                Some(0)
            );
            let last = windows_mouse_coordinate(origin + extent, origin, extent).unwrap();
            assert_eq!(last * extent / 65_536, extent - 1);
        }
        assert_eq!(windows_mouse_coordinate(0, 0, 0), None);
    }

    #[test]
    fn return_requires_entering_windows_and_releasing_held_inputs() {
        let displays = [Display("windows".into(), Rect(0., 0., 1600., 900.))];
        let (_, edge) = Edge::select(&displays, 0, None).unwrap();
        let mut gate = ReturnGate::default();
        assert_eq!(gate.observe(edge, (0., 420.), (-120, 0), false), None);
        assert_eq!(gate.observe(edge, (18., 420.), (18, 0), false), None);
        assert_eq!(gate.observe(edge, (0., 420.), (-18, 0), true), None);
        assert!(gate.observe(edge, (0., 420.), (-1, 0), false).is_some());
    }

    #[test]
    fn interior_monitor_boundary_is_not_a_crossing() {
        let displays = [
            Display("secondary".into(), Rect(-100., 0., 100., 100.)),
            Display("primary".into(), Rect(0., 0., 400., 200.)),
        ];
        let (_, edge) = Edge::select(&displays, 1, None).unwrap();
        assert_eq!(edge.crossing(-1., 100., 1, 0), None);
        assert_eq!(edge.crossing(399., 99.5, 1, 0), Some(0.5));
        assert_eq!(edge.crossing(399., 99.5, -1, 0), None);
        assert_eq!(edge.entry(0.5), (396., 99.5));
        assert!(!edge.rearmed(395., 99.5));
        assert!(edge.rearmed(383., 99.5));
        assert!(Edge::select(&displays[1..], 1, Some("secondary")).is_none());
    }

    #[test]
    fn connected_monitor_masks_the_covered_part_of_the_selected_edge() {
        let displays = [
            Display("primary".into(), Rect(0., 0., 200., 200.)),
            Display("right".into(), Rect(200., 0., 100., 80.)),
        ];
        let (_, edge) = Edge::select(&displays, 1, Some("primary")).unwrap();
        assert_eq!(edge.crossing(199., 30., 1, 0), None);
        assert_eq!(edge.crossing(199., 80., 1, 0), Some(0.0));
    }
}

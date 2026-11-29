//! SVG path data (`d` attribute) to shape segments: M L H V C S Q T A Z, absolute and relative,
//! implicit repeats. SVG's y axis points down; segments come out y up inside a `view` box
//! (y' = view - y), the box spanning 0..view on both axes.
use crate::Segment;

struct Lexer<'a> {
    s: &'a [u8],
    i: usize,
}

impl Lexer<'_> {
    fn skip(&mut self) {
        while self.i < self.s.len() && (self.s[self.i].is_ascii_whitespace() || self.s[self.i] == b',') {
            self.i += 1;
        }
    }
    fn command(&mut self) -> Option<u8> {
        self.skip();
        let c = *self.s.get(self.i)?;
        if c.is_ascii_alphabetic() {
            self.i += 1;
            Some(c)
        } else {
            None
        }
    }
    fn at_number(&mut self) -> bool {
        self.skip();
        self.s.get(self.i).is_some_and(|c| c.is_ascii_digit() || matches!(c, b'-' | b'+' | b'.'))
    }
    fn number(&mut self) -> Result<f32, String> {
        self.skip();
        let start = self.i;
        let mut seen_dot = false;
        let mut seen_e = false;
        if matches!(self.s.get(self.i), Some(b'-' | b'+')) {
            self.i += 1;
        }
        while let Some(&c) = self.s.get(self.i) {
            match c {
                b'0'..=b'9' => {}
                b'.' if !seen_dot && !seen_e => seen_dot = true,
                b'e' | b'E' if !seen_e => {
                    seen_e = true;
                    if matches!(self.s.get(self.i + 1), Some(b'-' | b'+')) {
                        self.i += 1;
                    }
                }
                _ => break,
            }
            self.i += 1;
        }
        std::str::from_utf8(&self.s[start..self.i])
            .ok()
            .and_then(|t| t.parse().ok())
            .ok_or_else(|| format!("bad number at byte {start} of the path"))
    }
    fn flag(&mut self) -> Result<bool, String> {
        self.skip();
        match self.s.get(self.i) {
            Some(b'0') => {
                self.i += 1;
                Ok(false)
            }
            Some(b'1') => {
                self.i += 1;
                Ok(true)
            }
            _ => Err(format!("bad arc flag at byte {} of the path", self.i)),
        }
    }
}

/// Parses SVG path data into segments, y flipped inside a `view` box.
pub fn parse_svg_path(d: &str, view: f32) -> Result<Vec<Segment>, String> {
    let mut lx = Lexer { s: d.as_bytes(), i: 0 };
    let mut out = Vec::new();
    let (mut cur, mut start) = ([0f32; 2], [0f32; 2]);
    // the last control point for S / T reflection
    let mut last_ctrl: Option<(u8, [f32; 2])> = None;
    let mut cmd = 0u8;
    let mut open = false;
    let flip = |p: [f32; 2]| [p[0], view - p[1]];
    let close = |out: &mut Vec<Segment>, cur: &mut [f32; 2], start: [f32; 2], open: &mut bool| {
        if *open && (cur[0] != start[0] || cur[1] != start[1]) {
            out.push(Segment::Line(flip(*cur), flip(start)));
        }
        *cur = start;
        *open = false;
    };
    loop {
        if let Some(c) = lx.command() {
            cmd = c;
        } else if !lx.at_number() {
            if lx.i < lx.s.len() {
                return Err(format!("unexpected '{}' at byte {} of the path", lx.s[lx.i] as char, lx.i));
            }
            break;
        } else if cmd == 0 {
            return Err("path data must start with a command".into());
        }
        let rel = cmd.is_ascii_lowercase();
        let base = if rel { cur } else { [0.0, 0.0] };
        let pt = |lx: &mut Lexer| -> Result<[f32; 2], String> { Ok([base[0] + lx.number()?, base[1] + lx.number()?]) };
        match cmd.to_ascii_uppercase() {
            b'M' => {
                close(&mut out, &mut cur, start, &mut open);
                let p = pt(&mut lx)?;
                out.push(Segment::Contour);
                (cur, start, open) = (p, p, true);
                // further pairs are line-tos
                cmd = if rel { b'l' } else { b'L' };
                last_ctrl = None;
            }
            b'L' => {
                let p = pt(&mut lx)?;
                out.push(Segment::Line(flip(cur), flip(p)));
                cur = p;
                last_ctrl = None;
            }
            b'H' => {
                let x = lx.number()? + if rel { cur[0] } else { 0.0 };
                let p = [x, cur[1]];
                out.push(Segment::Line(flip(cur), flip(p)));
                cur = p;
                last_ctrl = None;
            }
            b'V' => {
                let y = lx.number()? + if rel { cur[1] } else { 0.0 };
                let p = [cur[0], y];
                out.push(Segment::Line(flip(cur), flip(p)));
                cur = p;
                last_ctrl = None;
            }
            b'C' | b'S' => {
                let c1 = if cmd.eq_ignore_ascii_case(&b'C') {
                    pt(&mut lx)?
                } else {
                    match last_ctrl {
                        Some((b'C', c)) => [2.0 * cur[0] - c[0], 2.0 * cur[1] - c[1]],
                        _ => cur,
                    }
                };
                let (c2, p) = (pt(&mut lx)?, pt(&mut lx)?);
                out.push(Segment::Cubic(flip(cur), flip(c1), flip(c2), flip(p)));
                cur = p;
                last_ctrl = Some((b'C', c2));
            }
            b'Q' | b'T' => {
                let c = if cmd.eq_ignore_ascii_case(&b'Q') {
                    pt(&mut lx)?
                } else {
                    match last_ctrl {
                        Some((b'Q', c)) => [2.0 * cur[0] - c[0], 2.0 * cur[1] - c[1]],
                        _ => cur,
                    }
                };
                let p = pt(&mut lx)?;
                out.push(Segment::Quad(flip(cur), flip(c), flip(p)));
                cur = p;
                last_ctrl = Some((b'Q', c));
            }
            b'A' => {
                let (rx, ry, rot) = (lx.number()?, lx.number()?, lx.number()?);
                let (large, sweep) = (lx.flag()?, lx.flag()?);
                let p = pt(&mut lx)?;
                for [a, b, c, d] in arc_to_cubics(cur, p, rx, ry, rot, large, sweep) {
                    out.push(Segment::Cubic(flip(a), flip(b), flip(c), flip(d)));
                }
                cur = p;
                last_ctrl = None;
            }
            b'Z' => {
                close(&mut out, &mut cur, start, &mut open);
                last_ctrl = None;
                cmd = 0;
            }
            _ => return Err(format!("unsupported path command '{}'", cmd as char)),
        }
    }
    close(&mut out, &mut cur, start, &mut open);
    Ok(out)
}

/// An elliptical arc (SVG endpoint parameterization, F.6) as cubic Béziers of <= 90 degrees.
fn arc_to_cubics(p0: [f32; 2], p1: [f32; 2], rx: f32, ry: f32, rot_deg: f32, large: bool, sweep: bool) -> Vec<[[f32; 2]; 4]> {
    let (mut rx, mut ry) = (rx.abs() as f64, ry.abs() as f64);
    if rx < 1e-9 || ry < 1e-9 || (p0[0] == p1[0] && p0[1] == p1[1]) {
        let third = |t: f32| [p0[0] + (p1[0] - p0[0]) * t, p0[1] + (p1[1] - p0[1]) * t];
        return vec![[p0, third(1.0 / 3.0), third(2.0 / 3.0), p1]];
    }
    let phi = (rot_deg as f64).to_radians();
    let (sin, cos) = phi.sin_cos();
    let (x0, y0, x1, y1) = (p0[0] as f64, p0[1] as f64, p1[0] as f64, p1[1] as f64);
    let dx = (x0 - x1) / 2.0;
    let dy = (y0 - y1) / 2.0;
    let x1p = cos * dx + sin * dy;
    let y1p = -sin * dx + cos * dy;
    let lambda = (x1p * x1p) / (rx * rx) + (y1p * y1p) / (ry * ry);
    if lambda > 1.0 {
        rx *= lambda.sqrt();
        ry *= lambda.sqrt();
    }
    let num = rx * rx * ry * ry - rx * rx * y1p * y1p - ry * ry * x1p * x1p;
    let den = rx * rx * y1p * y1p + ry * ry * x1p * x1p;
    let mut co = (num / den).max(0.0).sqrt();
    if large == sweep {
        co = -co;
    }
    let cxp = co * rx * y1p / ry;
    let cyp = -co * ry * x1p / rx;
    let cx = cos * cxp - sin * cyp + (x0 + x1) / 2.0;
    let cy = sin * cxp + cos * cyp + (y0 + y1) / 2.0;
    let angle = |ux: f64, uy: f64, vx: f64, vy: f64| {
        let a = (ux * vx + uy * vy) / ((ux * ux + uy * uy).sqrt() * (vx * vx + vy * vy).sqrt());
        let s = if ux * vy - uy * vx < 0.0 { -1.0 } else { 1.0 };
        s * a.clamp(-1.0, 1.0).acos()
    };
    let t1 = angle(1.0, 0.0, (x1p - cxp) / rx, (y1p - cyp) / ry);
    let mut dt = angle((x1p - cxp) / rx, (y1p - cyp) / ry, (-x1p - cxp) / rx, (-y1p - cyp) / ry);
    if !sweep && dt > 0.0 {
        dt -= std::f64::consts::TAU;
    } else if sweep && dt < 0.0 {
        dt += std::f64::consts::TAU;
    }
    let n = (dt.abs() / std::f64::consts::FRAC_PI_2).ceil().max(1.0) as usize;
    let step = dt / n as f64;
    let k = 4.0 / 3.0 * (step / 4.0).tan();
    let at = |t: f64| {
        let (s, c) = t.sin_cos();
        (cx + rx * c * cos - ry * s * sin, cy + rx * c * sin + ry * s * cos, -rx * s * cos - ry * c * sin, -rx * s * sin + ry * c * cos)
    };
    (0..n)
        .map(|i| {
            let (ta, tb) = (t1 + step * i as f64, t1 + step * (i + 1) as f64);
            let (ax, ay, adx, ady) = at(ta);
            let (bx, by, bdx, bdy) = at(tb);
            let f = |x: f64, y: f64| [x as f32, y as f32];
            let a = if i == 0 { p0 } else { f(ax, ay) };
            let b = if i + 1 == n { p1 } else { f(bx, by) };
            [a, f(ax + k * adx, ay + k * ady), f(bx - k * bdx, by - k * bdy), b]
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_commands() {
        let s = parse_svg_path("M0 0 L10 0 l0 10 H0 z", 10.0).unwrap();
        assert_eq!(s[0], Segment::Contour);
        assert_eq!(s[1], Segment::Line([0.0, 10.0], [10.0, 10.0]));
        assert_eq!(s[2], Segment::Line([10.0, 10.0], [10.0, 0.0]));
        assert_eq!(s.len(), 5); // contour, 3 lines, the closing line
        let c = parse_svg_path("M0,0 C1,1 2,1 3,0 S5,-1 6,0 Q7,1 8,0 T10,0Z", 0.0).unwrap();
        assert!(matches!(c[2], Segment::Cubic(_, [x, y], _, _) if x == 4.0 && y == -(-1.0)));
        assert!(matches!(c[4], Segment::Quad(_, [x, y], _) if x == 9.0 && y == 1.0));
        assert!(parse_svg_path("M0 0 X1 1", 1.0).is_err());
    }

    #[test]
    fn arc_reaches_its_end() {
        let s = parse_svg_path("M0 5 A5 5 0 0 1 10 5 A5 5 0 0 1 0 5Z", 10.0).unwrap();
        let cubics: Vec<_> = s.iter().filter_map(|x| if let Segment::Cubic(a, _, _, d) = x { Some((*a, *d)) } else { None }).collect();
        assert_eq!(cubics.len(), 4); // two half circles of two quarters each
        assert_eq!(cubics[1].1, [10.0, 5.0]);
        // the first quarter passes the top of the circle (SVG y = 0 is y' = 10)
        assert!((cubics[0].1[1] - 10.0).abs() < 1e-4 && (cubics[0].1[0] - 5.0).abs() < 1e-4);
    }
}

//! RDP rectangles are always pixels. Only the virtual displays use this
//! second layout, in macOS points. Match a saved fallback by the full set of
//! primary-relative rectangles: the primary need not be entry zero.
use crate::monitor_layout::{Layout, SessionMonitor};
use std::str::FromStr;

#[derive(Clone, Debug, Default)]
pub struct Policy {
    fallback: Vec<(String, u32)>,
}

impl FromStr for Policy {
    type Err = &'static str;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let mut policy = Self::default();
        if s == "auto" {
            return Ok(policy);
        }
        for item in s.split(',') {
            let (rect, pct) = item.split_once('@').ok_or("expected WxH:X:Y@percent")?;
            let pct = pct
                .parse::<u32>()
                .ok()
                .filter(|p| (100..=200).contains(p))
                .ok_or("scale must be 100 to 200 percent")?;
            let mut parts = rect.split(':');
            let (w, h) = parts
                .next()
                .and_then(|s| s.split_once('x'))
                .ok_or("expected WxH")?;
            let valid_size = |s: &str| {
                s.parse::<u16>()
                    .is_ok_and(|n| (200..=8192).contains(&n) && n.to_string() == s)
            };
            let valid_origin = |s: &str| s.parse::<i16>().is_ok_and(|n| n.to_string() == s);
            if !valid_size(w)
                || !valid_size(h)
                || !(0..2).all(|_| parts.next().is_some_and(valid_origin))
                || parts.next().is_some()
                || policy.fallback.iter().any(|(key, _)| key == rect)
            {
                return Err("invalid or duplicate monitor rectangle");
            }
            policy.fallback.push((rect.to_owned(), pct));
        }
        if !(2..=16).contains(&policy.fallback.len())
            || policy
                .fallback
                .iter()
                .filter(|(key, _)| key.ends_with(":0:0"))
                .count()
                != 1
        {
            return Err("include all monitors and the primary at 0:0");
        }
        Ok(policy)
    }
}

impl Policy {
    pub fn resolve(
        &self,
        layout: &Layout,
        reported: &[Option<u32>],
    ) -> Option<Vec<SessionMonitor>> {
        let monitors = layout.monitors();
        let p = monitors[layout.primary()];
        let keys: Vec<_> = monitors
            .iter()
            .map(|m| {
                let x = i32::from(m.x) - i32::from(p.x);
                let y = i32::from(m.y) - i32::from(p.y);
                format!("{}x{}:{x}:{y}", m.width, m.height)
            })
            .collect();
        let saved = keys.len() == self.fallback.len()
            && keys
                .iter()
                .all(|k| self.fallback.iter().any(|(key, _)| key == k));
        let mut points = monitors.to_vec();
        for (i, m) in points.iter_mut().enumerate() {
            let key = &keys[i];
            let (percent, source) = match reported.get(i).copied().flatten() {
                Some(p @ 100..=200) => (p, "client"),
                Some(_) => (100, "unsupported"),
                None if saved => (self.fallback.iter().find(|(k, _)| k == key)?.1, "profile"),
                None => (100, "default"),
            };
            let length = |v: u16| ((u32::from(v) * 100 + percent / 2) / percent) as u16;
            m.width = length(m.width);
            m.height = length(m.height);
            tracing::info!(%key,percent,source,points=? (m.width,m.height),"multi-monitor UI scale");
        }
        if points == monitors {
            return None;
        }
        if points
            .iter()
            .any(|m| m.width > 4096 || m.height > 4096 || m.width < 200 || m.height < 200)
            || !arrange(monitors, &mut points, layout.primary())
        {
            tracing::warn!("multi-monitor: cannot place the scaled displays safely; using 1x");
            return None;
        }
        Some(points)
    }
}

// Align matching ends exactly. Otherwise map the midpoint of the common
// edge to the same global point on both displays, rounding only once.
fn offset(a: i32, b: i32, aw: i32, bw: i32, pa: i32, pb: i32) -> Option<i32> {
    let lo = a.max(b);
    let hi = (a + aw).min(b + bw);
    if hi <= lo {
        return None;
    }
    if a == b {
        return Some(0);
    }
    if a + aw == b + bw {
        return Some(pa - pb);
    }
    let mid = f64::from(lo + hi) / 2.;
    Some(
        ((mid - f64::from(a)) * f64::from(pa) / f64::from(aw)
            - (mid - f64::from(b)) * f64::from(pb) / f64::from(bw))
        .round() as i32,
    )
}

fn adjacent(
    a: SessionMonitor,
    b: SessionMonitor,
    pa: SessionMonitor,
    pb: SessionMonitor,
) -> Option<(i32, i32)> {
    let (ax, ay, aw, ah) = rect(a);
    let (bx, by, bw, bh) = rect(b);
    let (_, _, pw, ph) = rect(pa);
    let (_, _, qw, qh) = rect(pb);
    if ax + aw == bx || bx + bw == ax {
        Some((
            if ax < bx { pw } else { -qw },
            offset(ay, by, ah, bh, ph, qh)?,
        ))
    } else if ay + ah == by || by + bh == ay {
        Some((
            offset(ax, bx, aw, bw, pw, qw)?,
            if ay < by { ph } else { -qh },
        ))
    } else {
        None
    }
}

fn rect(m: SessionMonitor) -> (i32, i32, i32, i32) {
    (m.x.into(), m.y.into(), m.width.into(), m.height.into())
}

fn arrange(px: &[SessionMonitor], pt: &mut [SessionMonitor], primary: usize) -> bool {
    let mut pos = vec![None; px.len()];
    pos[primary] = Some((0, 0));
    let mut stack = vec![primary];
    while let Some(i) = stack.pop() {
        let Some((x, y)) = pos[i] else { return false };
        for j in 0..px.len() {
            if pos[j].is_some() {
                continue;
            }
            if let Some((dx, dy)) = adjacent(px[i], px[j], pt[i], pt[j]) {
                pos[j] = Some((x + dx, y + dy));
                stack.push(j);
            }
        }
    }
    let (left, top) = pos
        .iter()
        .flatten()
        .fold((0, 0), |(x, y), &(a, b)| (x.min(a), y.min(b)));
    for (i, p) in pos.into_iter().enumerate() {
        let Some((x, y)) = p else { return false };
        let (Ok(x), Ok(y)) = (u16::try_from(x - left), u16::try_from(y - top)) else {
            return false;
        };
        pt[i].x = x;
        pt[i].y = y;
        let (x, y, w, h) = rect(pt[i]);
        if pt[..i].iter().any(|m| {
            let (a, b, c, d) = rect(*m);
            x < a + c && a < x + w && y < b + d && b < y + h
        }) {
            return false;
        }
    }
    true
}

//! Qual versão é mais nova, pela regra de cada distribuição.

use std::cmp::Ordering;

/// Números sem limite de tamanho, com ou sem zeros na frente.
fn number(a: &str, b: &str) -> Ordering {
    let (a, b) = (a.trim_start_matches('0'), b.trim_start_matches('0'));
    a.len().cmp(&b.len()).then_with(|| a.cmp(b))
}

/// Separa o começo que satisfaz `keep`.
fn take(text: &str, keep: impl Fn(u8) -> bool) -> (&str, &str) {
    text.split_at(text.bytes().position(|b| !keep(b)).unwrap_or(text.len()))
}

/// A regra do dpkg: `época:versão-revisão`.
pub fn debian(a: &str, b: &str) -> Ordering {
    fn parts(v: &str) -> (&str, &str, &str) {
        let (epoch, rest) = v.trim().split_once(':').unwrap_or(("0", v.trim()));
        let (upstream, revision) = rest.rsplit_once('-').unwrap_or((rest, "0"));
        (epoch, upstream, revision)
    }
    // O til vem antes até do fim; letras vêm antes dos outros sinais.
    fn weight(b: Option<&u8>) -> i32 {
        match b {
            Some(b'~') => -1,
            None => 0,
            Some(b) if b.is_ascii_alphabetic() => i32::from(*b),
            Some(b) => i32::from(*b) + 256,
        }
    }
    fn piece(mut a: &str, mut b: &str) -> Ordering {
        while !a.is_empty() || !b.is_empty() {
            let (wa, ra) = take(a, |c| !c.is_ascii_digit());
            let (wb, rb) = take(b, |c| !c.is_ascii_digit());
            for i in 0..wa.len().max(wb.len()) {
                let order = weight(wa.as_bytes().get(i)).cmp(&weight(wb.as_bytes().get(i)));
                if order.is_ne() {
                    return order;
                }
            }
            let (na, ra) = take(ra, |c| c.is_ascii_digit());
            let (nb, rb) = take(rb, |c| c.is_ascii_digit());
            let order = number(na, nb);
            if order.is_ne() {
                return order;
            }
            (a, b) = (ra, rb);
        }
        Ordering::Equal
    }
    let (a, b) = (parts(a), parts(b));
    number(a.0, b.0).then_with(|| piece(a.1, b.1)).then_with(|| piece(a.2, b.2))
}

struct Alpine<'a> {
    numbers: Vec<&'a str>,
    letter: u8,
    suffixes: Vec<(i32, &'a str)>,
    revision: &'a str,
}

fn read(version: &str) -> Option<Alpine<'_>> {
    const SUFFIXES: [(&str, i32); 9] = [("alpha", -4), ("beta", -3), ("pre", -2), ("rc", -1), ("cvs", 1), ("svn", 2), ("git", 3), ("hg", 4), ("p", 5)];
    let digit = |c: u8| c.is_ascii_digit();
    let (body, revision) = match version.rsplit_once("-r") {
        Some((body, r)) if !r.is_empty() && r.bytes().all(digit) => (body, r),
        _ => (version, ""),
    };
    let body = body.split('~').next()?;
    let (mut numbers, mut rest) = (Vec::new(), body);
    loop {
        let (n, after) = take(rest, digit);
        if n.is_empty() {
            return None;
        }
        numbers.push(n);
        rest = after;
        match rest.strip_prefix('.') {
            Some(next) => rest = next,
            None => break,
        }
    }
    let letter = rest.bytes().next().filter(u8::is_ascii_lowercase).unwrap_or(0);
    if letter != 0 {
        rest = &rest[1..];
    }
    let mut suffixes = Vec::new();
    while let Some(next) = rest.strip_prefix('_') {
        let (name, after) = take(next, |c| c.is_ascii_lowercase());
        let weight = SUFFIXES.iter().find(|s| s.0 == name)?.1;
        let (n, after) = take(after, digit);
        suffixes.push((weight, n));
        rest = after;
    }
    rest.is_empty().then_some(Alpine { numbers, letter, suffixes, revision })
}

/// A regra do apk: `1.2.3a_rc1-r4`.
pub fn alpine(a: &str, b: &str) -> Ordering {
    let (Some(x), Some(y)) = (read(a.trim()), read(b.trim())) else { return debian(a, b) };
    for (i, (n, m)) in x.numbers.iter().zip(&y.numbers).enumerate() {
        // Depois do primeiro ponto, um zero na frente vale como casa decimal.
        let decimal = i > 0 && (n.starts_with('0') || m.starts_with('0'));
        let order = if decimal { n.cmp(m) } else { number(n, m) };
        if order.is_ne() {
            return order;
        }
    }
    let suffixes = || {
        for i in 0..x.suffixes.len().max(y.suffixes.len()) {
            let (s, t) = (x.suffixes.get(i).unwrap_or(&(0, "")), y.suffixes.get(i).unwrap_or(&(0, "")));
            let order = s.0.cmp(&t.0).then_with(|| number(s.1, t.1));
            if order.is_ne() {
                return order;
            }
        }
        Ordering::Equal
    };
    x.numbers.len().cmp(&y.numbers.len()).then(x.letter.cmp(&y.letter)).then_with(suffixes).then_with(|| number(x.revision, y.revision))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rising(compare: fn(&str, &str) -> Ordering, versions: &[&str]) {
        for (i, a) in versions.iter().enumerate() {
            for (j, b) in versions.iter().enumerate() {
                assert_eq!(compare(a, b), i.cmp(&j), "{a} e {b}");
            }
        }
    }

    #[test]
    fn debian_order() {
        rising(debian, &["1.0~beta1", "1.0~rc1-1", "1.0", "1.0-1~deb12u1", "1.0-1", "1.0-1+deb12u1", "1.0-1+deb12u2", "1.0-1+deb12u10", "1.0a-1", "1.0+dfsg-1", "1.0.1-1", "1.9-1", "1.10-1", "2024a-0", "1:0.1-1"]);
        assert_eq!(debian("1.01-1", "1.1-1"), Ordering::Equal);
        assert_eq!(debian("99999999999999999999999-1", "100000000000000000000000-1"), Ordering::Less);
    }

    #[test]
    fn alpine_order() {
        rising(alpine, &["1.2_alpha", "1.2_alpha2", "1.2_beta", "1.2_pre1", "1.2_rc1", "1.2_rc1-r1", "1.2", "1.2-r1", "1.2-r9", "1.2-r10", "1.2_git20240101", "1.2_p1", "1.2_p2-r0", "1.2a", "1.2b-r3", "1.2.0", "1.2.1", "1.3", "1.10", "2.0", "10.0"]);
        assert_eq!(alpine("1.1", "1.02"), Ordering::Greater);
        assert_eq!(alpine("3.0.15-r1", "3.0.15-r0"), Ordering::Greater);
    }
}

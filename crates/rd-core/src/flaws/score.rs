//! A nota de 0 a 10 de uma falha, calculada do vetor CVSS.

/// A maior nota entre os vetores que dá para ler (CVSS 2 e 3).
pub fn of<'a>(vectors: impl Iterator<Item = (&'a str, &'a str)>) -> Option<f64> {
    let (mut two, mut three): (Option<f64>, Option<f64>) = (None, None);
    for (kind, vector) in vectors {
        let (best, score) = match kind {
            "CVSS_V3" => (&mut three, v3(vector)),
            "CVSS_V2" => (&mut two, v2(vector)),
            _ => continue,
        };
        if let Some(score) = score {
            *best = Some(best.unwrap_or(0.0).max(score));
        }
    }
    three.or(two)
}

fn part<'a>(vector: &'a str, key: &str) -> Option<&'a str> {
    vector.split('/').find_map(|p| p.split_once(':').filter(|(k, _)| *k == key)).map(|p| p.1)
}

fn pick(vector: &str, key: &str, values: &[(&str, f64)]) -> Option<f64> {
    let letter = part(vector, key)?;
    values.iter().find(|v| v.0 == letter).map(|v| v.1)
}

fn v3(vector: &str) -> Option<f64> {
    let wide = match part(vector, "S")? {
        "C" => true,
        "U" => false,
        _ => return None,
    };
    let harm = |key| pick(vector, key, &[("H", 0.56), ("L", 0.22), ("N", 0.0)]);
    let base = 1.0 - (1.0 - harm("C")?) * (1.0 - harm("I")?) * (1.0 - harm("A")?);
    let impact = if wide { 7.52 * (base - 0.029) - 3.25 * (base - 0.02_f64).powi(15) } else { 6.42 * base };
    let rights = if wide { [("N", 0.85), ("L", 0.68), ("H", 0.5)] } else { [("N", 0.85), ("L", 0.62), ("H", 0.27)] };
    let ease = 8.22
        * pick(vector, "AV", &[("N", 0.85), ("A", 0.62), ("L", 0.55), ("P", 0.2)])?
        * pick(vector, "AC", &[("L", 0.77), ("H", 0.44)])?
        * pick(vector, "PR", &rights)?
        * pick(vector, "UI", &[("N", 0.85), ("R", 0.62)])?;
    if impact <= 0.0 {
        return Some(0.0);
    }
    let score = if wide { 1.08 * (impact + ease) } else { impact + ease }.min(10.0);
    // Uma casa, sempre para cima, sem os erros do ponto flutuante.
    let whole = (score * 100_000.0).round() as i64;
    Some(if whole % 10_000 == 0 { whole as f64 / 100_000.0 } else { ((whole / 10_000) + 1) as f64 / 10.0 })
}

fn v2(vector: &str) -> Option<f64> {
    let harm = |key| pick(vector, key, &[("N", 0.0), ("P", 0.275), ("C", 0.66)]);
    let impact = 10.41 * (1.0 - (1.0 - harm("C")?) * (1.0 - harm("I")?) * (1.0 - harm("A")?));
    let ease = 20.0
        * pick(vector, "AV", &[("L", 0.395), ("A", 0.646), ("N", 1.0)])?
        * pick(vector, "AC", &[("H", 0.35), ("M", 0.61), ("L", 0.71)])?
        * pick(vector, "Au", &[("M", 0.45), ("S", 0.56), ("N", 0.704)])?;
    let factor = if impact == 0.0 { 0.0 } else { 1.176 };
    Some((((0.6 * impact) + (0.4 * ease) - 1.5) * factor * 10.0).round() / 10.0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scores_match_the_published_ones() {
        for (vector, score) in [
            ("CVSS:3.1/AV:N/AC:L/PR:N/UI:N/S:C/C:H/I:H/A:H", 10.0),
            ("CVSS:3.1/AV:N/AC:L/PR:N/UI:N/S:U/C:H/I:H/A:H", 9.8),
            ("CVSS:3.1/AV:N/AC:L/PR:N/UI:N/S:U/C:H/I:N/A:N", 7.5),
            ("CVSS:3.1/AV:L/AC:L/PR:L/UI:N/S:U/C:H/I:H/A:H", 7.8),
            ("CVSS:3.0/AV:N/AC:L/PR:N/UI:R/S:C/C:L/I:L/A:N", 6.1),
            ("CVSS:3.1/AV:N/AC:L/PR:N/UI:N/S:U/C:N/I:N/A:N", 0.0),
        ] {
            assert_eq!(v3(vector), Some(score), "{vector}");
        }
        assert_eq!(v2("AV:N/AC:L/Au:N/C:P/I:P/A:P"), Some(7.5));
        assert_eq!(v2("AV:N/AC:M/Au:N/C:C/I:C/A:C"), Some(9.3));
        assert_eq!(v3("CVSS:3.1/AV:N"), None);
        assert_eq!(of([("CVSS_V2", "AV:N/AC:L/Au:N/C:P/I:P/A:P"), ("CVSS_V3", "CVSS:3.0/AV:N/AC:L/PR:N/UI:R/S:C/C:L/I:L/A:N"), ("CVSS_V4", "x")].into_iter()), Some(6.1));
        assert_eq!(of([("CVSS_V4", "x")].into_iter()), None);
    }
}

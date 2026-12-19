use std::fs;
use std::path::Path;

use anyhow::{bail, Context, Result};

pub fn validate_theta(values: &[f64], dim: usize) -> Result<()> {
    if values.len() != dim {
        bail!("theta needs {dim} values, got {}", values.len());
    }
    if let Some(index) = values.iter().position(|value| !value.is_finite()) {
        bail!("theta value {index} is not finite");
    }
    Ok(())
}

pub fn read_theta(path: &Path) -> Result<Vec<f64>> {
    let data = fs::read(path).with_context(|| format!("cannot read {}", path.display()))?;
    if data.len() % 8 != 0 {
        bail!(
            "theta file {} size is not a multiple of 8 bytes",
            path.display()
        );
    }
    let values = data
        .chunks_exact(8)
        .map(|chunk| f64::from_le_bytes(chunk.try_into().expect("eight-byte chunk")))
        .collect();
    Ok(values)
}

pub fn write_theta(path: &Path, values: &[f64]) -> Result<()> {
    if let Some(index) = values.iter().position(|value| !value.is_finite()) {
        bail!("cannot save non-finite theta value at {index}");
    }
    let mut data = Vec::with_capacity(values.len() * 8);
    for value in values {
        data.extend_from_slice(&value.to_le_bytes());
    }
    let temporary = path.with_extension(match path.extension() {
        Some(extension) => format!("{}.tmp", extension.to_string_lossy()),
        None => "tmp".to_string(),
    });
    fs::write(&temporary, &data)
        .with_context(|| format!("cannot write {}", temporary.display()))?;
    fs::rename(&temporary, path).with_context(|| format!("cannot replace {}", path.display()))?;
    Ok(())
}

pub fn resolve_theta(spec: &str, defaults: &[f64]) -> Result<Vec<f64>> {
    match spec {
        "defaults" => Ok(defaults.to_vec()),
        "zero" => Ok(vec![0.0; defaults.len()]),
        path => {
            let values = read_theta(Path::new(path))?;
            validate_theta(&values, defaults.len())?;
            Ok(values)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn theta_round_trip_preserves_bits() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("theta.bin");
        let values = vec![0.0, -0.0, 1.5, -2.25, 1e-300, f64::MAX];
        write_theta(&path, &values).unwrap();
        let read = read_theta(&path).unwrap();
        assert_eq!(read.len(), values.len());
        for (left, right) in read.iter().zip(&values) {
            assert_eq!(left.to_bits(), right.to_bits());
        }
    }

    #[test]
    fn rejects_non_multiple_size_and_non_finite_values() {
        let dir = tempfile::tempdir().unwrap();
        let bad = dir.path().join("bad.bin");
        fs::write(&bad, [0u8; 9]).unwrap();
        assert!(read_theta(&bad).is_err());
        assert!(write_theta(&dir.path().join("out.bin"), &[f64::NAN]).is_err());
        assert!(validate_theta(&[1.0, f64::INFINITY], 2).is_err());
        assert!(validate_theta(&[1.0], 2).is_err());
    }

    #[test]
    fn resolves_special_and_file_specs() {
        let defaults = [2.0, -3.0];
        assert_eq!(resolve_theta("defaults", &defaults).unwrap(), defaults);
        assert_eq!(resolve_theta("zero", &defaults).unwrap(), [0.0, 0.0]);
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("theta.bin");
        write_theta(&path, &[4.0, 5.0]).unwrap();
        assert_eq!(
            resolve_theta(path.to_str().unwrap(), &defaults).unwrap(),
            [4.0, 5.0]
        );
        assert!(resolve_theta(path.to_str().unwrap(), &[0.0; 3]).is_err());
    }
}

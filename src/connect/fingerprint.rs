use std::path::Path;
use std::sync::atomic::AtomicBool;

use anyhow::Result;

use crate::game::runner::MatchWorker;
use crate::game::{EngineBinaries, MatchError, MatchJob, MatchOptions, PlayerResult};
use crate::platform::Platform;
use crate::rules::mixed_seed;

pub const FNV_OFFSET: u64 = 1469598103934665603;
pub const FNV_PRIME: u64 = 1099511628211;
pub const FINGERPRINT_PIECES: u64 = 100;
pub const FINGERPRINT_BUDGET: u64 = 100;
pub const FINGERPRINT_SEED: u64 = 1;

pub struct FingerprintHasher {
    digest: u64,
}

impl FingerprintHasher {
    pub fn new() -> Self {
        Self { digest: FNV_OFFSET }
    }

    pub fn mix(&mut self, value: u64) {
        self.digest ^= value;
        self.digest = self.digest.wrapping_mul(FNV_PRIME);
    }

    pub fn mix_player(&mut self, player: &PlayerResult) {
        self.mix(player.attack);
        self.mix(player.clear);
        self.mix(player.moves);
        self.mix(u64::from(player.dead));
        self.mix(player.b2b);
        self.mix(player.b2b_break);
    }

    pub fn finish_hex(&self) -> String {
        format!("{:016x}", self.digest)
    }
}

pub fn compute_fingerprint(binary: &Path, platform: Platform) -> Result<String> {
    compute_single_fingerprint(binary, platform)
}

pub fn compute_engines_fingerprint(engines: &EngineBinaries, platform: Platform) -> Result<String> {
    let first = compute_single_fingerprint(&engines.first, platform)?;
    let Some(second_binary) = &engines.second else {
        return Ok(first);
    };
    let second = compute_single_fingerprint(second_binary, platform)?;
    let mut hasher = FingerprintHasher::new();
    hasher.mix(
        u64::from_str_radix(&first, 16)
            .map_err(|error| anyhow::anyhow!("invalid first engine fingerprint: {error}"))?,
    );
    hasher.mix(
        u64::from_str_radix(&second, 16)
            .map_err(|error| anyhow::anyhow!("invalid second engine fingerprint: {error}"))?,
    );
    Ok(hasher.finish_hex())
}

fn compute_single_fingerprint(binary: &Path, platform: Platform) -> Result<String> {
    let mut worker = MatchWorker::spawn(binary)?;
    let theta = worker
        .handshake()
        .platform(platform)
        .map_err(anyhow::Error::msg)?
        .default_theta
        .clone();
    let mut hasher = FingerprintHasher::new();
    let mut pieces: u64 = 0;
    let mut dead: u64 = 0;
    let mut matches: u64 = 0;
    let cancel = AtomicBool::new(false);
    while pieces + dead < FINGERPRINT_PIECES {
        let remaining = FINGERPRINT_PIECES - pieces - dead;
        let moves = (remaining / 2 + 1).max(1);
        let job = MatchJob {
            platform,
            theta_first: theta.clone(),
            theta_second: theta.clone(),
            seed_first: mixed_seed(FINGERPRINT_SEED, matches * 2),
            seed_second: mixed_seed(FINGERPRINT_SEED, matches * 2 + 1),
            options: MatchOptions {
                moves,
                budget: FINGERPRINT_BUDGET,
                ..MatchOptions::default()
            },
            label: String::new(),
            ..MatchJob::default()
        };
        let result = worker
            .run(&job, &cancel, None)
            .map_err(|error| match error {
                MatchError::Engine(error) => error,
                other => anyhow::anyhow!(other),
            })
            .map_err(|error| {
                error.context(format!(
                    "fingerprint match {matches} on platform {platform} failed"
                ))
            })?;
        for player in [&result.first, &result.second] {
            pieces += player.moves;
            if player.dead {
                dead += 1;
            }
            hasher.mix_player(player);
        }
        matches += 1;
    }
    Ok(hasher.finish_hex())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::connect::test_engine_binary;

    #[test]
    fn fnv_hasher_matches_known_vectors() {
        let mut hasher = FingerprintHasher::new();
        let first = PlayerResult {
            attack: 5,
            raw_attack: 5,
            clear: 2,
            moves: 7,
            dead: true,
            ..PlayerResult::default()
        };
        hasher.mix_player(&first);
        assert_eq!(hasher.finish_hex(), "352aa5d9e9c6c15c");
        let mut changed = first.clone();
        changed.b2b = 1;
        let mut changed_hasher = FingerprintHasher::new();
        changed_hasher.mix_player(&changed);
        assert_ne!(changed_hasher.finish_hex(), "352aa5d9e9c6c15c");

        let mut hasher = FingerprintHasher::new();
        let player = PlayerResult {
            attack: 10,
            raw_attack: 10,
            clear: 3,
            moves: 4,
            dead: false,
            ..PlayerResult::default()
        };
        hasher.mix_player(&player);
        let player = PlayerResult {
            attack: 20,
            raw_attack: 20,
            clear: 5,
            moves: 9,
            dead: true,
            ..PlayerResult::default()
        };
        hasher.mix_player(&player);
        assert_eq!(hasher.finish_hex(), "bf5427bb305eead9");

        let mut hasher = FingerprintHasher::new();
        hasher.mix(0);
        assert_eq!(hasher.finish_hex(), "44bd2bd473ccf799");
        assert_eq!(hasher.finish_hex().len(), 16);
    }

    #[test]
    fn fingerprint_matches_real_engine() {
        let Some(binary) = test_engine_binary() else {
            println!("skipping fingerprint engine test: set HAIPA_ENGINE to a haipa_engine binary");
            return;
        };
        let toj = compute_fingerprint(&binary, Platform::Toj).unwrap();
        assert_eq!(toj.len(), 16);
        assert!(toj
            .chars()
            .all(|character| character.is_ascii_hexdigit() && !character.is_ascii_uppercase()));
        let again = compute_fingerprint(&binary, Platform::Toj).unwrap();
        assert_eq!(toj, again);
        let botris = compute_fingerprint(&binary, Platform::Botris).unwrap();
        assert_eq!(botris.len(), 16);
        assert_ne!(toj, botris);
    }
}

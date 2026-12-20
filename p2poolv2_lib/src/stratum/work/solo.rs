// SPDX-FileCopyrightText: 2026 Bright Builds LLC
// SPDX-License-Identifier: MIT OR Apache-2.0

use crate::accounting::OutputPair;
use bitcoin::{Address, Amount};

use super::error::WorkError;

/// Build direct coinbase payouts from one miner's accepted solo terms.
pub(crate) fn outputs(
    reward_sats: u64,
    miner: &Address,
    service: Option<&Address>,
    fee_basis_points: u16,
) -> Result<Vec<OutputPair>, WorkError> {
    if fee_basis_points >= 10_000 {
        return Err(WorkError {
            message: "solo fee must be below 10000 basis points".to_owned(),
        });
    }
    let service_sats = u64::try_from(
        u128::from(reward_sats) * u128::from(fee_basis_points) / 10_000,
    )
    .map_err(|error| WorkError {
        message: format!("solo fee overflow: {error}"),
    })?;
    if fee_basis_points > 0 && service_sats == 0 {
        return Err(WorkError {
            message: "solo fee rounds to zero".to_owned(),
        });
    }
    let miner_sats = reward_sats
        .checked_sub(service_sats)
        .ok_or_else(|| WorkError {
            message: "solo fee exceeds available reward".to_owned(),
        })?;
    let mut result = Vec::with_capacity(if service_sats > 0 { 2 } else { 1 });
    result.push(OutputPair {
        address: miner.clone(),
        amount: Amount::from_sat(miner_sats),
    });
    if service_sats > 0 {
        let service = service.ok_or_else(|| WorkError {
            message: "solo service address is missing".to_owned(),
        })?;
        result.push(OutputPair {
            address: service.clone(),
            amount: Amount::from_sat(service_sats),
        });
    }
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn miner() -> Address {
        "tb1qyazxde6558qj6z3d9np5e6msmrspwpf6k0qggk"
            .parse::<bitcoin::Address<_>>()
            .expect("fixed address")
            .assume_checked()
    }

    #[test]
    fn two_point_one_percent_rounds_down_and_keeps_the_remainder_with_miner() {
        // Arrange
        let address = miner();

        // Act
        let result = outputs(5_000_001_047, &address, Some(&address), 210).expect("valid payout");

        // Assert
        assert_eq!(result[0].amount.to_sat(), 4_895_001_026);
        assert_eq!(result[1].amount.to_sat(), 105_000_021);
    }

    #[test]
    fn zero_fee_has_one_spendable_output() {
        // Arrange
        let address = miner();

        // Act
        let result = outputs(5_000_001_047, &address, None, 0).expect("valid payout");

        // Assert
        assert_eq!(result.len(), 1);
        assert_eq!(result[0].amount.to_sat(), 5_000_001_047);
    }

    #[test]
    fn positive_fee_requires_a_service_address() {
        // Arrange
        let address = miner();

        // Act
        let result = outputs(5_000_000_000, &address, None, 210);

        // Assert
        assert!(result.is_err());
    }

    #[test]
    fn excessive_fee_is_rejected() {
        // Arrange
        let address = miner();

        // Act
        let result = outputs(5_000_000_000, &address, Some(&address), 10_001);

        // Assert
        assert!(result.is_err());
    }
}

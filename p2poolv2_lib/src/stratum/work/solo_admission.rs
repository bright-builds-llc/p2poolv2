// SPDX-FileCopyrightText: 2026 Bright Builds LLC
// SPDX-License-Identifier: MIT OR Apache-2.0

use bitcoin::{Address, Block, CompactTarget, Target, Transaction, TxOut};
use bitcoindrpc::BitcoindRpcClient;

use crate::stratum::message_handlers::submit::build_full_block;

use super::error::WorkError;
use super::gbt::compute_merkle_root_from_branches;

use super::tracker::JobDetails;

/// Validate the actual job's payout and exact block before releasing it.
pub(crate) async fn admit(
    job: &JobDetails,
    extranonce1: &str,
    miner: &Address,
    service: Option<&Address>,
    fee_basis_points: u16,
    rpc: &BitcoindRpcClient,
) -> Result<(), WorkError> {
    let coinbase_hex = format!(
        "{}{}{}{}",
        job.coinbase1, extranonce1, "0000000000000000", job.coinbase2
    );
    let coinbase_bytes = hex::decode(coinbase_hex).map_err(|error| WorkError {
        message: format!("invalid solo coinbase hex: {error}"),
    })?;
    let coinbase: Transaction =
        bitcoin::consensus::deserialize(&coinbase_bytes).map_err(|error| WorkError {
            message: format!("invalid solo coinbase: {error}"),
        })?;
    let template = &job.blocktemplate;
    validate_payout_outputs(
        &coinbase.output,
        template.coinbasevalue,
        template.default_witness_commitment.as_deref(),
        miner,
        service,
        fee_basis_points,
    )?;

    let bits = CompactTarget::from_unprefixed_hex(&template.bits).map_err(|error| WorkError {
        message: format!("invalid template bits: {error}"),
    })?;
    let target = hex::decode(&template.target).map_err(|error| WorkError {
        message: format!("invalid template target: {error}"),
    })?;
    if Target::from_compact(bits).to_be_bytes() != target.as_slice() {
        return Err(reward_mismatch());
    }
    let previous = template
        .previousblockhash
        .parse()
        .map_err(|error| WorkError {
            message: format!("invalid previous block: {error}"),
        })?;
    let merkle_root =
        compute_merkle_root_from_branches(coinbase.compute_txid(), &job.template_merkle_branches);
    let header = bitcoin::block::Header {
        version: bitcoin::block::Version::from_consensus(template.version),
        prev_blockhash: previous,
        merkle_root,
        time: template.curtime,
        bits,
        nonce: 0,
    };
    let block: Block = build_full_block(header, coinbase, template);
    if !block.check_merkle_root() || !block.check_witness_commitment() {
        return Err(WorkError {
            message: "solo block commitment mismatch".to_owned(),
        });
    }
    let proposal: serde_json::Value = rpc
        .request(
            "getblocktemplate",
            vec![serde_json::json!({
                "mode": "proposal",
                "rules": ["segwit"],
                "data": bitcoin::consensus::encode::serialize_hex(&block)
            })],
        )
        .await
        .map_err(|_| WorkError {
            message: "solo proposal unavailable".to_owned(),
        })?;
    if !proposal.is_null() {
        return Err(WorkError {
            message: "solo proposal rejected".to_owned(),
        });
    }
    Ok(())
}

fn validate_payout_outputs(
    actual: &[TxOut],
    reward_sats: u64,
    witness_script: Option<&str>,
    miner: &Address,
    service: Option<&Address>,
    fee_basis_points: u16,
) -> Result<(), WorkError> {
    let paying = if fee_basis_points == 0 { 1 } else { 2 };
    let extra_count = 2 + usize::from(witness_script.is_some());
    if actual.len() != paying + extra_count || fee_basis_points >= 10_000 || reward_sats == 0 {
        return Err(reward_mismatch());
    }
    let miner_sats = actual[0].value.to_sat();
    if actual[0].script_pubkey != miner.script_pubkey() || miner_sats == 0 {
        return Err(reward_mismatch());
    }

    // Check the floor inequality directly on serialized amounts, independently of construction.
    let service_sats = if fee_basis_points > 0 {
        let service = service.ok_or_else(reward_mismatch)?;
        let paid = actual[1].value.to_sat();
        let expected = u128::from(reward_sats) * u128::from(fee_basis_points);
        let lower = u128::from(paid) * 10_000;
        if paid == 0
            || expected < lower
            || expected >= lower + 10_000
            || service == miner
            || actual[1].script_pubkey != service.script_pubkey()
        {
            return Err(reward_mismatch());
        }
        paid
    } else {
        0
    };
    if miner_sats.checked_add(service_sats) != Some(reward_sats) {
        return Err(reward_mismatch());
    }
    let extras = &actual[paying..];
    if extras
        .iter()
        .any(|item| item.value.to_sat() != 0 || !item.script_pubkey.is_op_return())
    {
        return Err(reward_mismatch());
    }
    let [.., padding, commitment] = extras else {
        return Err(reward_mismatch());
    };
    let [0x6a, length, bytes @ ..] = padding.script_pubkey.as_bytes() else {
        return Err(reward_mismatch());
    };
    let script = commitment.script_pubkey.as_bytes();
    if bytes.len() != usize::from(*length)
        || bytes.len() >= 64
        || bytes.iter().any(|byte| *byte != 0)
        || script.len() != 34
        || !script.starts_with(&[0x6a, 0x20])
    {
        return Err(reward_mismatch());
    }
    if let Some(witness_script) = witness_script
        && extras[0].script_pubkey.to_hex_string() != witness_script
    {
        return Err(reward_mismatch());
    }

    Ok(())
}

fn reward_mismatch() -> WorkError {
    WorkError {
        message: "solo reward policy mismatch".to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::stratum::work::solo::outputs;
    use bitcoin::opcodes::all::OP_RETURN;

    #[test]
    fn wrong_service_amount_is_refused_before_admission() {
        // Arrange
        let miner = "tb1qyazxde6558qj6z3d9np5e6msmrspwpf6k0qggk"
            .parse::<bitcoin::Address<_>>()
            .expect("fixed miner address")
            .assume_checked();
        let service = "tb1q3udk7r26qs32ltf9nmqrjaaa7tr55qmkk30q5d"
            .parse::<bitcoin::Address<_>>()
            .expect("fixed service address")
            .assume_checked();
        let payouts =
            outputs(5_000_001_047, &miner, Some(&service), 210).expect("valid payout terms");
        let zero = TxOut {
            value: bitcoin::Amount::ZERO,
            script_pubkey: bitcoin::script::Builder::new()
                .push_opcode(OP_RETURN)
                .into_script(),
        };
        let actual = [
            TxOut {
                value: payouts[0].amount,
                script_pubkey: miner.script_pubkey(),
            },
            TxOut {
                value: bitcoin::Amount::from_sat(105_000_022),
                script_pubkey: service.script_pubkey(),
            },
            zero.clone(),
            zero,
        ];

        // Act
        let result =
            validate_payout_outputs(&actual, 5_000_001_047, None, &miner, Some(&service), 210);

        // Assert
        assert!(result.is_err());
    }

    #[test]
    fn another_service_script_is_refused_before_admission() {
        // Arrange
        let miner = "tb1qyazxde6558qj6z3d9np5e6msmrspwpf6k0qggk"
            .parse::<bitcoin::Address<_>>()
            .expect("fixed miner address")
            .assume_checked();
        let service = "tb1q3udk7r26qs32ltf9nmqrjaaa7tr55qmkk30q5d"
            .parse::<bitcoin::Address<_>>()
            .expect("fixed service address")
            .assume_checked();
        let payouts =
            outputs(5_000_001_047, &miner, Some(&service), 210).expect("valid payout terms");
        let zero = TxOut {
            value: bitcoin::Amount::ZERO,
            script_pubkey: bitcoin::script::Builder::new()
                .push_opcode(OP_RETURN)
                .into_script(),
        };
        let actual = [
            TxOut {
                value: payouts[0].amount,
                script_pubkey: miner.script_pubkey(),
            },
            TxOut {
                value: payouts[1].amount,
                script_pubkey: miner.script_pubkey(),
            },
            zero.clone(),
            zero,
        ];

        // Act
        let result =
            validate_payout_outputs(&actual, 5_000_001_047, None, &miner, Some(&service), 210);

        // Assert
        assert!(result.is_err());
    }
}

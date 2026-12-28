use std::sync::Arc;

use crate::dhke::construct_proofs;
use crate::nuts::{nut12, BlindSignature, BlindedMessage, Id, Keys, Proofs, SecretKey};
use crate::secret::Secret;
use crate::wallet::Wallet;
use crate::{Amount, Error};

/// How strictly returned signature amounts must match requested output amounts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SignatureAmountValidation {
    /// Returned signature amounts must exactly match the requested output amounts.
    Exact,
    /// A zero-amount requested output is a placeholder and may receive any amount.
    AllowZeroAmountPlaceholder,
}

/// Witness proving that every mint-returned [`BlindSignature`] was validated
/// against the wallet's requested blinded messages (count, keyset ID, amount
/// policy, and DLEQ proof when present).
///
/// Routing wallet proof construction through [`ValidatedSignatures::construct_proofs`]
/// makes it impossible to unblind unvalidated mint signatures by forgetting the
/// validation step.
#[derive(Debug)]
#[must_use = "ValidatedSignatures must be unblinded into proofs"]
pub(crate) struct ValidatedSignatures {
    signatures: Vec<BlindSignature>,
}

impl ValidatedSignatures {
    /// Unblinds the validated signatures into wallet [`Proofs`].
    pub(crate) fn construct_proofs(
        self,
        rs: Vec<SecretKey>,
        secrets: Vec<Secret>,
        keys: &Keys,
    ) -> Result<Proofs, Error> {
        Ok(construct_proofs(self.signatures, rs, secrets, keys)?)
    }
}

/// Validate mint-returned blind signatures against the wallet's requested outputs
/// and return a [`ValidatedSignatures`] witness for proof construction.
///
/// The mint controls the `amount` and `keyset_id` fields in each returned
/// [`BlindSignature`], so callers must verify those fields against the
/// corresponding premint blinded message before constructing wallet proofs.
///
/// Use [`SignatureAmountValidation::Exact`] for mint/swap responses where the
/// wallet requested a specific denomination. Use
/// [`SignatureAmountValidation::AllowZeroAmountPlaceholder`] for NUT-08/NUT-09
/// style outputs where the wallet sends amount `0` and the mint fills in the
/// actual change or restored amount. DLEQ proofs are optional for compatibility,
/// but when present they are verified after the signature metadata has been
/// cross-checked.
pub(crate) async fn validate_mint_response_signatures<'a>(
    wallet: &Wallet,
    signatures: Vec<BlindSignature>,
    blinded_messages: impl IntoIterator<Item = &'a BlindedMessage>,
    amount_validation: SignatureAmountValidation,
) -> Result<ValidatedSignatures, Error> {
    let blinded_messages = blinded_messages.into_iter().collect::<Vec<_>>();

    if signatures.len() != blinded_messages.len() {
        return Err(Error::InvalidMintResponse(format!(
            "mint signatures ({}) does not match secrets sent ({})",
            signatures.len(),
            blinded_messages.len()
        )));
    }

    let mut cached_keys: Option<(Id, Arc<Keys>)> = None;

    for (sig, blinded_message) in signatures.iter().zip(blinded_messages) {
        let amount_matches = match amount_validation {
            SignatureAmountValidation::Exact => sig.amount == blinded_message.amount,
            SignatureAmountValidation::AllowZeroAmountPlaceholder => {
                blinded_message.amount == Amount::ZERO || sig.amount == blinded_message.amount
            }
        };

        if !amount_matches {
            return Err(Error::InvalidMintResponse(format!(
                "mint signature amount ({}) does not match requested amount ({})",
                sig.amount, blinded_message.amount
            )));
        }

        if sig.keyset_id != blinded_message.keyset_id {
            return Err(Error::InvalidMintResponse(format!(
                "mint signature keyset ({}) does not match requested keyset ({})",
                sig.keyset_id, blinded_message.keyset_id
            )));
        }

        let keys = match &cached_keys {
            Some((id, keys)) if *id == sig.keyset_id => keys,
            _ => {
                let loaded = wallet
                    .keyset_keys_with_policy(sig.keyset_id, Default::default())
                    .await?;
                &cached_keys.insert((sig.keyset_id, loaded)).1
            }
        };
        let key = keys.amount_key(sig.amount).ok_or(Error::AmountKey)?;
        match sig.verify_dleq(key, blinded_message.blinded_secret) {
            Ok(_) | Err(nut12::Error::MissingDleqProof) => (),
            Err(_) => return Err(Error::CouldNotVerifyDleq),
        }
    }

    Ok(ValidatedSignatures { signatures })
}

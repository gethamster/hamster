//! The login Keychain's local, application-scoped ACL permits unattended signing
//! by the creating executable. We only request the public point and signatures.
use anyhow::{Result, anyhow, bail, ensure};
use security_framework::{
    item::{ItemClass, ItemSearchOptions, KeyClass, Location, Reference, SearchResult},
    key::{Algorithm, GenerateKeyOptions, KeyType, SecKey},
};
use uuid::Uuid;

pub struct MachineKey(SecKey);

fn label(id: Uuid) -> String {
    format!("Hamster Build {id}")
}

impl MachineKey {
    pub fn create(id: Uuid) -> Result<Self> {
        let mut options = GenerateKeyOptions::default();
        options
            .set_key_type(KeyType::ec_sec_prime_random())
            .set_size_in_bits(384)
            .set_label(label(id))
            .set_location(Location::DefaultFileKeychain);
        let key = SecKey::new(&options)
            .map_err(|_| anyhow!("Unlock the login Keychain and start registration again."))?;
        Ok(Self(key))
    }

    pub fn load(id: Uuid) -> Result<Self> {
        let items = ItemSearchOptions::new()
            .class(ItemClass::key())
            .key_class(KeyClass::private())
            .label(&label(id))
            .load_refs(true)
            .search()?;
        let Some(SearchResult::Ref(Reference::Key(key))) = items.into_iter().next() else {
            bail!("Keychain could not find the runner key. Register this Mac again.");
        };
        let machine = Self(key);
        machine.public_key()?;
        Ok(machine)
    }

    pub fn public_key(&self) -> Result<Vec<u8>> {
        let point = self
            .0
            .public_key()
            .and_then(|k| k.external_representation())
            .ok_or_else(|| {
                anyhow!("Keychain could not read the public key. Register this Mac again.")
            })?;
        ensure!(
            point.len() == 97 && point[0] == 4,
            "The runner needs a P-384 key. Register this Mac again."
        );
        Ok(point.to_vec())
    }

    pub fn sign(&self, message: &[u8]) -> Result<Vec<u8>> {
        self.0
            .create_signature(Algorithm::ECDSASignatureMessageX962SHA384, message)
            .map_err(|_| {
                anyhow!(
                    "Keychain could not sign the request. Unlock the login Keychain and try again."
                )
            })
    }

    pub fn remove(self) -> Result<()> {
        if let Some(public) = self.0.public_key() {
            let _ = public.delete();
        }
        self.0.delete()?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ring::signature::{ECDSA_P384_SHA384_ASN1, UnparsedPublicKey};

    #[test]
    #[ignore = "uses a temporary login Keychain item on macOS"]
    fn login_keychain_round_trip() -> Result<()> {
        let id = Uuid::new_v4();
        let key = MachineKey::create(id)?;
        let result = (|| {
            let loaded = MachineKey::load(id)?;
            let point = key.public_key()?;
            ensure!(point == loaded.public_key()?);
            let signature = loaded.sign(b"registration test")?;
            let verifier = UnparsedPublicKey::new(&ECDSA_P384_SHA384_ASN1, point);
            ensure!(verifier.verify(b"registration test", &signature).is_ok());
            ensure!(verifier.verify(b"other", &signature).is_err());
            Ok(())
        })();
        key.remove()?;
        result
    }
}

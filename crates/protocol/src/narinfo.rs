use std::fmt;
use std::str::FromStr;

use crate::{
    Compression, Error, FileHash, FileSize, NarHash, NarSize, Nix32, PublicKey, STORE_DIR,
    SecretKey, Signature, StorePath,
};

const WHAT: &str = "narinfo";
const NO_DERIVER: &str = "unknown-deriver";

/// The `CA` field: how a content addressed path was made, for example
/// `fixed:r:sha256:<nix32>` or `text:sha256:<nix32>`. The text is validated
/// and kept as written.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct ContentAddress(String);

impl ContentAddress {
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl FromStr for ContentAddress {
    type Err = Error;

    fn from_str(input: &str) -> Result<Self, Error> {
        let fail = |reason: &str| Error::new("content address", input, reason);
        let (rest, text) = if let Some(rest) = input.strip_prefix("text:") {
            (rest, true)
        } else if let Some(rest) = input.strip_prefix("fixed:") {
            (rest.strip_prefix("r:").unwrap_or(rest), false)
        } else {
            return Err(fail("expected the prefix `text:` or `fixed:`"));
        };
        let (algorithm, digest) = rest
            .split_once(':')
            .ok_or_else(|| fail("expected `<algorithm>:<hash>`"))?;
        let digest_bytes = match (algorithm, text) {
            ("sha256", _) => 32,
            ("md5", false) => 16,
            ("sha1", false) => 20,
            ("sha512", false) => 64,
            _ => return Err(fail("unsupported hash algorithm")),
        };
        if digest.len() != Nix32::encoded_len(digest_bytes) {
            return Err(fail("the hash has the wrong length"));
        }
        Nix32::decode(digest).map_err(|e| fail(e.reason()))?;
        Ok(Self(input.to_owned()))
    }
}

impl fmt::Display for ContentAddress {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// A `.narinfo` file: what a binary cache says about one store path.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NarInfo {
    pub store_path: StorePath,
    pub url: String,
    pub compression: Compression,
    pub file_hash: Option<FileHash>,
    pub file_size: Option<FileSize>,
    pub nar_hash: NarHash,
    pub nar_size: NarSize,
    pub references: Vec<StorePath>,
    pub deriver: Option<StorePath>,
    pub signatures: Vec<Signature>,
    pub ca: Option<ContentAddress>,
}

impl NarInfo {
    /// The text that is signed: `1;<path>;<nar hash>;<nar size>;<references>`,
    /// with full store paths and the references sorted as Nix sorts them.
    pub fn fingerprint(&self) -> String {
        let references: Vec<String> = self
            .sorted_references()
            .iter()
            .map(|basename| format!("{STORE_DIR}/{basename}"))
            .collect();
        format!(
            "1;{};{};{};{}",
            self.store_path,
            self.nar_hash,
            self.nar_size,
            references.join(",")
        )
    }

    /// The reference basenames as Nix keeps them: a set ordered by string.
    fn sorted_references(&self) -> Vec<String> {
        let mut references: Vec<String> = self.references.iter().map(StorePath::basename).collect();
        references.sort_unstable();
        references.dedup();
        references
    }

    /// Signs the fingerprint with `key`. An earlier signature by a key of the
    /// same name is replaced.
    pub fn sign(&mut self, key: &SecretKey) {
        let signature = key.sign(self.fingerprint().as_bytes());
        self.signatures
            .retain(|existing| existing.key_name() != signature.key_name());
        self.signatures.push(signature);
    }

    /// True when at least one signature is by a trusted key of the same name
    /// and signs the fingerprint.
    pub fn verify(&self, trusted: &[PublicKey]) -> bool {
        let fingerprint = self.fingerprint();
        self.signatures.iter().any(|signature| {
            trusted
                .iter()
                .any(|key| key.verifies(fingerprint.as_bytes(), signature))
        })
    }
}

impl fmt::Display for NarInfo {
    /// Writes the fields in the order Nix does, one line each.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        writeln!(f, "StorePath: {}", self.store_path)?;
        writeln!(f, "URL: {}", self.url)?;
        writeln!(f, "Compression: {}", self.compression)?;
        if let Some(hash) = &self.file_hash {
            writeln!(f, "FileHash: {hash}")?;
        }
        if let Some(size) = self.file_size {
            writeln!(f, "FileSize: {size}")?;
        }
        writeln!(f, "NarHash: {}", self.nar_hash)?;
        writeln!(f, "NarSize: {}", self.nar_size)?;
        writeln!(f, "References: {}", self.sorted_references().join(" "))?;
        if let Some(deriver) = &self.deriver {
            writeln!(f, "Deriver: {}", deriver.basename())?;
        }
        for signature in &self.signatures {
            writeln!(f, "Sig: {signature}")?;
        }
        if let Some(ca) = &self.ca {
            writeln!(f, "CA: {ca}")?;
        }
        Ok(())
    }
}

/// The fields seen while reading, before the required ones are checked.
#[derive(Default)]
struct Fields {
    store_path: Option<StorePath>,
    url: Option<String>,
    compression: Option<Compression>,
    file_hash: Option<FileHash>,
    file_size: Option<FileSize>,
    nar_hash: Option<NarHash>,
    nar_size: Option<NarSize>,
    references: Option<Vec<StorePath>>,
    deriver: Option<StorePath>,
    signatures: Vec<Signature>,
    ca: Option<ContentAddress>,
}

impl Fields {
    fn read(&mut self, key: &str, value: &str) -> Result<(), Error> {
        match key {
            "StorePath" => once(&mut self.store_path, key, value.parse()?),
            "URL" if value.is_empty() => Err(Error::new(WHAT, value, "the URL is empty")),
            "URL" => once(&mut self.url, key, value.to_owned()),
            "Compression" => once(&mut self.compression, key, value.parse()?),
            "FileHash" => once(&mut self.file_hash, key, value.parse()?),
            "FileSize" => once(&mut self.file_size, key, value.parse()?),
            "NarHash" => once(&mut self.nar_hash, key, value.parse()?),
            "NarSize" => once(&mut self.nar_size, key, value.parse()?),
            "References" => once(&mut self.references, key, parse_references(value)?),
            "Deriver" => {
                self.deriver = parse_deriver(value)?;
                Ok(())
            }
            "Sig" => {
                self.signatures.push(value.parse()?);
                Ok(())
            }
            "CA" => once(&mut self.ca, key, value.parse()?),
            _ => Ok(()),
        }
    }

    fn finish(self) -> Result<NarInfo, Error> {
        let path = self.store_path.as_ref().map(StorePath::to_string);
        let missing = |field: &str| {
            let reason = format!("{field} is missing");
            match &path {
                Some(path) => Error::new(WHAT, path.as_str(), reason),
                None => Error::without_input(WHAT, reason),
            }
        };
        Ok(NarInfo {
            store_path: self.store_path.ok_or_else(|| missing("StorePath"))?,
            url: self.url.ok_or_else(|| missing("URL"))?,
            compression: self.compression.unwrap_or(Compression::Bzip2),
            file_hash: self.file_hash,
            file_size: self.file_size,
            nar_hash: self.nar_hash.ok_or_else(|| missing("NarHash"))?,
            nar_size: self.nar_size.ok_or_else(|| missing("NarSize"))?,
            references: self.references.unwrap_or_default(),
            deriver: self.deriver,
            signatures: self.signatures,
            ca: self.ca,
        })
    }
}

fn once<T>(slot: &mut Option<T>, key: &str, value: T) -> Result<(), Error> {
    if slot.replace(value).is_some() {
        return Err(Error::new(WHAT, key, "the field appears twice"));
    }
    Ok(())
}

fn parse_references(value: &str) -> Result<Vec<StorePath>, Error> {
    value.split_ascii_whitespace().map(str::parse).collect()
}

fn parse_deriver(value: &str) -> Result<Option<StorePath>, Error> {
    if value == NO_DERIVER || value.is_empty() {
        return Ok(None);
    }
    value.parse().map(Some)
}

impl FromStr for NarInfo {
    type Err = Error;

    /// Unknown fields are ignored, a missing `Compression` means bzip2, as in Nix.
    fn from_str(text: &str) -> Result<Self, Error> {
        let mut fields = Fields::default();
        for line in text.lines().filter(|line| !line.is_empty()) {
            let (key, value) = line
                .split_once(':')
                .ok_or_else(|| Error::new(WHAT, line, "expected `<Field>: <value>`"))?;
            let value = value.strip_prefix(' ').unwrap_or(value);
            fields.read(key, value).map_err(|source| {
                Error::new(WHAT, line, format!("field {key}: {}", source.reason()))
            })?;
        }
        fields.finish()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validates_content_addresses() {
        let sha256 = Nix32::encode(&[1; 32]);
        let md5 = Nix32::encode(&[1; 16]);
        let sha1 = Nix32::encode(&[1; 20]);
        let cases = [
            ("text sha256", format!("text:sha256:{sha256}"), true),
            ("fixed md5", format!("fixed:md5:{md5}"), true),
            (
                "fixed recursive sha256",
                format!("fixed:r:sha256:{sha256}"),
                true,
            ),
            ("text sha1", format!("text:sha1:{sha1}"), false),
            ("fixed git sha1", format!("fixed:git:sha1:{sha1}"), false),
            ("unknown prefix", format!("other:sha256:{sha256}"), false),
            ("wrong hash length", format!("fixed:sha256:{md5}"), false),
            ("no hash", "fixed:sha256".to_owned(), false),
        ];
        for (name, input, valid) in cases {
            let result = input.parse::<ContentAddress>();
            assert_eq!(result.is_ok(), valid, "{name}: {input}: {result:?}");
        }
    }
}

//! A NAR writer for tests: the serialization `nix-store --dump` produces for
//! a regular file, a symlink or a directory tree.

use std::collections::BTreeMap;

/// One node of a NAR archive.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Entry {
    File {
        contents: Vec<u8>,
        executable: bool,
    },
    Symlink {
        target: String,
    },
    /// Entries are written sorted by name, as Nix does.
    Directory(BTreeMap<String, Entry>),
}

impl Entry {
    pub fn file(contents: impl Into<Vec<u8>>) -> Self {
        Self::File {
            contents: contents.into(),
            executable: false,
        }
    }

    pub fn executable(contents: impl Into<Vec<u8>>) -> Self {
        Self::File {
            contents: contents.into(),
            executable: true,
        }
    }

    pub fn symlink(target: impl Into<String>) -> Self {
        Self::Symlink {
            target: target.into(),
        }
    }

    pub fn directory<'a>(entries: impl IntoIterator<Item = (&'a str, Entry)>) -> Self {
        Self::Directory(
            entries
                .into_iter()
                .map(|(name, entry)| (name.to_owned(), entry))
                .collect(),
        )
    }

    /// The archive with Nix's header `nix-archive-1`.
    pub fn to_nar(&self) -> Vec<u8> {
        let mut out = Vec::new();
        write_str(&mut out, b"nix-archive-1");
        self.write_node(&mut out);
        out
    }

    fn write_node(&self, out: &mut Vec<u8>) {
        write_str(out, b"(");
        write_str(out, b"type");
        match self {
            Self::File {
                contents,
                executable,
            } => {
                write_str(out, b"regular");
                if *executable {
                    write_str(out, b"executable");
                    write_str(out, b"");
                }
                write_str(out, b"contents");
                write_str(out, contents);
            }
            Self::Symlink { target } => {
                write_str(out, b"symlink");
                write_str(out, b"target");
                write_str(out, target.as_bytes());
            }
            Self::Directory(entries) => {
                write_str(out, b"directory");
                for (name, entry) in entries {
                    write_str(out, b"entry");
                    write_str(out, b"(");
                    write_str(out, b"name");
                    write_str(out, name.as_bytes());
                    write_str(out, b"node");
                    entry.write_node(out);
                    write_str(out, b")");
                }
            }
        }
        write_str(out, b")");
    }
}

/// A length as 8 bytes little endian, the bytes, zero padding to a multiple of 8.
fn write_str(out: &mut Vec<u8>, bytes: &[u8]) {
    out.extend_from_slice(&(bytes.len() as u64).to_le_bytes());
    out.extend_from_slice(bytes);
    out.resize(out.len().next_multiple_of(8), 0);
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::os::unix::fs::{PermissionsExt, symlink};
    use std::path::Path;
    use std::process::Command;

    use super::*;

    fn write_to_disk(entry: &Entry, path: &Path) {
        match entry {
            Entry::File {
                contents,
                executable,
            } => {
                fs::write(path, contents).unwrap();
                let mode = if *executable { 0o755 } else { 0o644 };
                fs::set_permissions(path, fs::Permissions::from_mode(mode)).unwrap();
            }
            Entry::Symlink { target } => symlink(target, path).unwrap(),
            Entry::Directory(entries) => {
                fs::create_dir(path).unwrap();
                for (name, entry) in entries {
                    write_to_disk(entry, &path.join(name));
                }
            }
        }
    }

    fn nix_store_dump(path: &Path) -> Vec<u8> {
        let output = Command::new("nix-store")
            .arg("--dump")
            .arg(path)
            .output()
            .expect("nix-store runs, it is in the dev shell and on the CI runner");
        assert!(output.status.success(), "{output:?}");
        output.stdout
    }

    #[test]
    fn matches_nix_store_dump_byte_for_byte() {
        let cases = [
            ("regular file", Entry::file("hello")),
            ("empty file", Entry::file("")),
            ("padded file", Entry::file("12345678")),
            ("executable file", Entry::executable("#!/bin/sh\n")),
            ("symlink", Entry::symlink("../target/file")),
            ("empty directory", Entry::directory([])),
            (
                "tree",
                Entry::directory([
                    ("b.txt", Entry::file("b")),
                    ("a.txt", Entry::file("a")),
                    ("bin", Entry::directory([("run", Entry::executable("run"))])),
                    ("link", Entry::symlink("a.txt")),
                    ("empty", Entry::directory([])),
                    (
                        "z",
                        Entry::directory([(
                            "nested",
                            Entry::directory([("deep.txt", Entry::file("deep"))]),
                        )]),
                    ),
                ]),
            ),
        ];
        let dir = tempfile::tempdir().unwrap();
        for (name, entry) in cases {
            let path = dir.path().join(name.replace(' ', "-"));
            write_to_disk(&entry, &path);
            assert_eq!(entry.to_nar(), nix_store_dump(&path), "{name}");
        }
    }
}

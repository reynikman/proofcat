// Ported from DIT-Pro (https://github.com/WillZ5/DIT-Pro), MIT License,
// Copyright (c) 2026 WillZ. See repository NOTICE. Adapted for Meta Report offload mode.

//! ASC MHL XML Writer & Parser — Manifest and chain file I/O.
//!
//! Generates ASC MHL v2.0 compliant XML using `quick-xml`.
//!
//! Manifest structure:
//! ```xml
//! <?xml version="1.0" encoding="UTF-8"?>
//! <hashlist version="2.0" xmlns="urn:ASC:MHL:v2.0">
//!   <creatorinfo> ... </creatorinfo>
//!   <processinfo> ... </processinfo>
//!   <hashes> ... </hashes>
//! </hashlist>
//! ```
//!
//! Chain file structure:
//! ```xml
//! <?xml version="1.0" encoding="UTF-8"?>
//! <ascmhldirectory xmlns="urn:ASC:MHL:DIRECTORY:v2.0">
//!   <hashlist sequencenr="1">
//!     <path>0001_MediaRoot_2024-01-15_120000Z.mhl</path>
//!     <c4>...</c4>
//!   </hashlist>
//! </ascmhldirectory>
//! ```

use anyhow::{Context, Result};
use quick_xml::events::{BytesDecl, BytesEnd, BytesStart, BytesText, Event};
use quick_xml::Writer;
use std::io::Cursor;
use std::path::Path;

use crate::offload::copy_engine::atomic_writer::AtomicWriter;
use crate::offload::hash_engine::HashAlgorithm;

use super::{MhlChainEntry, MhlGeneration, MhlHashEntry, CHAIN_NAMESPACE, MHL_NAMESPACE};

/// Convert a HashAlgorithm to the ASC MHL XML element name
fn algorithm_to_xml_name(algo: &HashAlgorithm) -> &'static str {
    match algo {
        HashAlgorithm::XXH64 => "xxh64",
        HashAlgorithm::XXH3 => "xxh3",
        HashAlgorithm::XXH128 => "xxh128",
        HashAlgorithm::BLAKE3 => "blake3",
        HashAlgorithm::SHA256 => "sha256",
        HashAlgorithm::SHA1 => "sha1",
        HashAlgorithm::C4 => "c4",
        HashAlgorithm::MD5 => "md5",
    }
}

fn asc_mhl_hash_order(algorithm: HashAlgorithm) -> u8 {
    match algorithm {
        HashAlgorithm::C4 => 0,
        HashAlgorithm::MD5 => 1,
        HashAlgorithm::SHA1 => 2,
        HashAlgorithm::XXH128 => 3,
        HashAlgorithm::XXH3 => 4,
        HashAlgorithm::XXH64 => 5,
        HashAlgorithm::BLAKE3 => 6,
        HashAlgorithm::SHA256 => 7,
    }
}

/// Write a complete ASC MHL manifest XML file.
pub async fn write_manifest(path: &Path, generation: &MhlGeneration) -> Result<()> {
    let xml_bytes = generate_manifest_xml(generation)?;
    atomic_write(path, &xml_bytes)
        .await
        .with_context(|| format!("Failed to durably write manifest: {:?}", path))?;
    Ok(())
}

/// Generate manifest XML bytes in memory.
fn generate_manifest_xml(generation: &MhlGeneration) -> Result<Vec<u8>> {
    if generation.creator_info.hostname.is_none() {
        anyhow::bail!("ASC MHL v2 creatorinfo requires a hostname");
    }
    if generation.root_content_hash.is_some() != generation.root_structure_hash.is_some() {
        anyhow::bail!("ASC MHL v2 requires root content and structure hashes together");
    }

    let mut writer = Writer::new_with_indent(Cursor::new(Vec::new()), b' ', 2);

    // XML declaration
    writer.write_event(Event::Decl(BytesDecl::new("1.0", Some("UTF-8"), None)))?;

    // <hashlist version="2.0" xmlns="urn:ASC:MHL:v2.0">
    let mut hashlist = BytesStart::new("hashlist");
    hashlist.push_attribute(("version", "2.0"));
    hashlist.push_attribute(("xmlns", MHL_NAMESPACE));
    writer.write_event(Event::Start(hashlist))?;

    // <creatorinfo>
    write_creator_info(&mut writer, generation)?;

    // <processinfo>
    write_process_info(&mut writer, generation)?;

    // <hashes> is optional, but when present its XSD choice requires at least
    // one serializable file or directory hash.
    if generation.hash_entries.iter().any(|entry| {
        entry
            .hashes
            .iter()
            .any(|hash| hash.algorithm.is_asc_mhl_compatible())
    }) || generation
        .directory_hashes
        .iter()
        .any(|entry| entry.hash_algorithm.is_asc_mhl_compatible())
    {
        write_hashes(&mut writer, generation)?;
    }

    // </hashlist>
    writer.write_event(Event::End(BytesEnd::new("hashlist")))?;

    let result = writer.into_inner().into_inner();
    Ok(result)
}

/// Write <creatorinfo> section
fn write_creator_info(
    writer: &mut Writer<Cursor<Vec<u8>>>,
    generation: &MhlGeneration,
) -> Result<()> {
    let info = &generation.creator_info;

    writer.write_event(Event::Start(BytesStart::new("creatorinfo")))?;

    // <creationdate>
    write_text_element(
        writer,
        "creationdate",
        &generation.creation_date.to_rfc3339(),
    )?;

    // <hostname>
    if let Some(ref hostname) = info.hostname {
        write_text_element(writer, "hostname", hostname)?;
    }

    // <tool version="...">name</tool>
    let mut tool_elem = BytesStart::new("tool");
    tool_elem.push_attribute(("version", info.tool_version.as_str()));
    writer.write_event(Event::Start(tool_elem))?;
    writer.write_event(Event::Text(BytesText::new(&info.tool_name)))?;
    writer.write_event(Event::End(BytesEnd::new("tool")))?;

    // XSD sequence: author* precedes location and comment. Author is simple
    // content with contact details as attributes, not nested child elements.
    for author in &info.authors {
        let mut author_element = BytesStart::new("author");
        if let Some(ref email) = author.email {
            author_element.push_attribute(("email", email.as_str()));
        }
        if let Some(ref phone) = author.phone {
            author_element.push_attribute(("phone", phone.as_str()));
        }
        if let Some(ref role) = author.role {
            author_element.push_attribute(("role", role.as_str()));
        }
        writer.write_event(Event::Start(author_element))?;
        writer.write_event(Event::Text(BytesText::new(&author.name)))?;
        writer.write_event(Event::End(BytesEnd::new("author")))?;
    }

    if let Some(ref location) = info.location {
        write_text_element(writer, "location", location)?;
    }

    if let Some(ref comment) = info.comment {
        write_text_element(writer, "comment", comment)?;
    }

    writer.write_event(Event::End(BytesEnd::new("creatorinfo")))?;
    Ok(())
}

/// Validate that a digest string matches the declared hash algorithm format.
fn validate_digest_for_algorithm(algo: &HashAlgorithm, digest: &str) -> Result<()> {
    let valid = match algo {
        HashAlgorithm::XXH64 | HashAlgorithm::XXH3 => {
            digest.len() == 16 && digest.bytes().all(|b| b.is_ascii_hexdigit())
        }
        HashAlgorithm::MD5 | HashAlgorithm::XXH128 => {
            digest.len() == 32 && digest.bytes().all(|b| b.is_ascii_hexdigit())
        }
        HashAlgorithm::SHA1 => digest.len() == 40 && digest.bytes().all(|b| b.is_ascii_hexdigit()),
        HashAlgorithm::SHA256 | HashAlgorithm::BLAKE3 => {
            digest.len() == 64 && digest.bytes().all(|b| b.is_ascii_hexdigit())
        }
        HashAlgorithm::C4 => digest.starts_with("c4") && digest.len() == 90,
    };
    if !valid {
        anyhow::bail!(
            "Digest length/format does not match declared ASC MHL algorithm {}",
            algorithm_to_xml_name(algo)
        );
    }
    Ok(())
}

/// Write <processinfo> section
fn write_process_info(
    writer: &mut Writer<Cursor<Vec<u8>>>,
    generation: &MhlGeneration,
) -> Result<()> {
    writer.write_event(Event::Start(BytesStart::new("processinfo")))?;

    // <process>
    write_text_element(writer, "process", &generation.process_type.to_string())?;

    // <roothash>
    if generation.hash_algorithm.is_asc_mhl_compatible()
        && (generation.root_content_hash.is_some() || generation.root_structure_hash.is_some())
    {
        let hash_algo_name = algorithm_to_xml_name(&generation.hash_algorithm);
        let hashdate = generation.creation_date.to_rfc3339();

        writer.write_event(Event::Start(BytesStart::new("roothash")))?;

        // <content>
        if let Some(ref content_hash) = generation.root_content_hash {
            validate_digest_for_algorithm(&generation.hash_algorithm, content_hash)?;
            writer.write_event(Event::Start(BytesStart::new("content")))?;
            write_hash_element(writer, hash_algo_name, content_hash, None, Some(&hashdate))?;
            writer.write_event(Event::End(BytesEnd::new("content")))?;
        }

        // <structure>
        if let Some(ref structure_hash) = generation.root_structure_hash {
            validate_digest_for_algorithm(&generation.hash_algorithm, structure_hash)?;
            writer.write_event(Event::Start(BytesStart::new("structure")))?;
            write_hash_element(
                writer,
                hash_algo_name,
                structure_hash,
                None,
                Some(&hashdate),
            )?;
            writer.write_event(Event::End(BytesEnd::new("structure")))?;
        }

        writer.write_event(Event::End(BytesEnd::new("roothash")))?;
    }

    // <ignore>
    if !generation.ignore_patterns.is_empty() {
        writer.write_event(Event::Start(BytesStart::new("ignore")))?;
        for pattern in &generation.ignore_patterns {
            write_text_element(writer, "pattern", pattern)?;
        }
        writer.write_event(Event::End(BytesEnd::new("ignore")))?;
    }

    writer.write_event(Event::End(BytesEnd::new("processinfo")))?;
    Ok(())
}

/// Write <hashes> section with all file entries
fn write_hashes(writer: &mut Writer<Cursor<Vec<u8>>>, generation: &MhlGeneration) -> Result<()> {
    writer.write_event(Event::Start(BytesStart::new("hashes")))?;

    // File hash entries
    for entry in &generation.hash_entries {
        if !entry
            .hashes
            .iter()
            .any(|hash| hash.algorithm.is_asc_mhl_compatible())
        {
            continue;
        }
        write_hash_entry(writer, entry)?;
    }

    // Directory hash entries
    for dir_entry in &generation.directory_hashes {
        if !dir_entry.hash_algorithm.is_asc_mhl_compatible() {
            continue;
        }
        let hash_algo_name = algorithm_to_xml_name(&dir_entry.hash_algorithm);
        let hashdate = dir_entry.hash_date.to_rfc3339();

        writer.write_event(Event::Start(BytesStart::new("directoryhash")))?;

        // <path lastmodificationdate="...">
        let mut path_elem = BytesStart::new("path");
        path_elem.push_attribute((
            "lastmodificationdate",
            dir_entry.last_modified.to_rfc3339().as_str(),
        ));
        writer.write_event(Event::Start(path_elem))?;
        writer.write_event(Event::Text(BytesText::new(&dir_entry.path)))?;
        writer.write_event(Event::End(BytesEnd::new("path")))?;

        // <content>
        writer.write_event(Event::Start(BytesStart::new("content")))?;
        write_hash_element(
            writer,
            hash_algo_name,
            &dir_entry.content_hash,
            None,
            Some(&hashdate),
        )?;
        writer.write_event(Event::End(BytesEnd::new("content")))?;

        // <structure>
        writer.write_event(Event::Start(BytesStart::new("structure")))?;
        write_hash_element(
            writer,
            hash_algo_name,
            &dir_entry.structure_hash,
            None,
            Some(&hashdate),
        )?;
        writer.write_event(Event::End(BytesEnd::new("structure")))?;

        writer.write_event(Event::End(BytesEnd::new("directoryhash")))?;
    }

    writer.write_event(Event::End(BytesEnd::new("hashes")))?;
    Ok(())
}

/// Write a single <hash> entry for a file
fn write_hash_entry(writer: &mut Writer<Cursor<Vec<u8>>>, entry: &MhlHashEntry) -> Result<()> {
    writer.write_event(Event::Start(BytesStart::new("hash")))?;

    // <path size="..." lastmodificationdate="...">relative/path</path>
    let mut path_elem = BytesStart::new("path");
    path_elem.push_attribute(("size", entry.file_size.to_string().as_str()));
    path_elem.push_attribute((
        "lastmodificationdate",
        entry.last_modified.to_rfc3339().as_str(),
    ));
    writer.write_event(Event::Start(path_elem))?;
    writer.write_event(Event::Text(BytesText::new(&entry.path)))?;
    writer.write_event(Event::End(BytesEnd::new("path")))?;

    // ASC MHL v2 uses an XSD sequence, so caller order is not semantically free.
    let mut hashes: Vec<_> = entry
        .hashes
        .iter()
        .filter(|hash| hash.algorithm.is_asc_mhl_compatible())
        .collect();
    hashes.sort_by_key(|hash| asc_mhl_hash_order(hash.algorithm));
    for hash in hashes {
        let algo_name = algorithm_to_xml_name(&hash.algorithm);
        write_hash_element(
            writer,
            algo_name,
            &hash.hex_digest,
            Some(&hash.action.to_string()),
            Some(&hash.hash_date.to_rfc3339()),
        )?;
    }

    writer.write_event(Event::End(BytesEnd::new("hash")))?;
    Ok(())
}

/// Write a hash algorithm element like <xxh64 action="original" hashdate="...">hexvalue</xxh64>
fn write_hash_element(
    writer: &mut Writer<Cursor<Vec<u8>>>,
    element_name: &str,
    hex_digest: &str,
    action: Option<&str>,
    hashdate: Option<&str>,
) -> Result<()> {
    let mut elem = BytesStart::new(element_name);
    if let Some(action_val) = action {
        elem.push_attribute(("action", action_val));
    }
    if let Some(date_val) = hashdate {
        elem.push_attribute(("hashdate", date_val));
    }
    writer.write_event(Event::Start(elem))?;
    writer.write_event(Event::Text(BytesText::new(hex_digest)))?;
    writer.write_event(Event::End(BytesEnd::new(element_name)))?;
    Ok(())
}

/// Helper: write a simple <tag>text</tag> element
fn write_text_element(writer: &mut Writer<Cursor<Vec<u8>>>, tag: &str, text: &str) -> Result<()> {
    writer.write_event(Event::Start(BytesStart::new(tag)))?;
    writer.write_event(Event::Text(BytesText::new(text)))?;
    writer.write_event(Event::End(BytesEnd::new(tag)))?;
    Ok(())
}

// ─── Chain File I/O ───────────────────────────────────────────────────────────

/// Write the ascmhl_chain.xml file
pub async fn write_chain_file(path: &Path, chain: &[MhlChainEntry]) -> Result<()> {
    let xml_bytes = generate_chain_xml(chain)?;
    atomic_write(path, &xml_bytes)
        .await
        .with_context(|| format!("Failed to durably write chain file: {:?}", path))?;
    Ok(())
}

async fn atomic_write(path: &Path, bytes: &[u8]) -> Result<()> {
    let mut writer = AtomicWriter::new(path).await?;
    writer.write(bytes).await?;
    writer.finalize().await
}

/// Generate chain XML bytes in memory
fn generate_chain_xml(chain: &[MhlChainEntry]) -> Result<Vec<u8>> {
    if chain.is_empty() {
        anyhow::bail!("ASC MHL directory v2 requires at least one hashlist");
    }

    let mut writer = Writer::new_with_indent(Cursor::new(Vec::new()), b' ', 2);

    // XML declaration
    writer.write_event(Event::Decl(BytesDecl::new("1.0", Some("UTF-8"), None)))?;

    // <ascmhldirectory xmlns="urn:ASC:MHL:DIRECTORY:v2.0">
    let mut root = BytesStart::new("ascmhldirectory");
    root.push_attribute(("xmlns", CHAIN_NAMESPACE));
    writer.write_event(Event::Start(root))?;

    for entry in chain {
        // <hashlist sequencenr="N">
        let mut hashlist = BytesStart::new("hashlist");
        hashlist.push_attribute(("sequencenr", entry.sequence_nr.to_string().as_str()));
        writer.write_event(Event::Start(hashlist))?;

        // <path>filename.mhl</path>
        write_text_element(&mut writer, "path", &entry.path)?;

        // ASC MHL directory v2.0 requires C4 for manifest references.
        write_text_element(&mut writer, "c4", &entry.reference_hash)?;

        // </hashlist>
        writer.write_event(Event::End(BytesEnd::new("hashlist")))?;
    }

    // </ascmhldirectory>
    writer.write_event(Event::End(BytesEnd::new("ascmhldirectory")))?;

    let result = writer.into_inner().into_inner();
    Ok(result)
}

/// Parse an existing ascmhl_chain.xml file and return chain entries
pub async fn parse_chain_file(path: &Path) -> Result<Vec<MhlChainEntry>> {
    let meta = tokio::fs::metadata(path)
        .await
        .with_context(|| format!("Failed to stat chain file: {:?}", path))?;
    if meta.len() > super::verifier::MAX_CHAIN_FILE_BYTES as u64 {
        anyhow::bail!(
            "ASC MHL chain file exceeds maximum supported size ({} bytes): {:?}",
            super::verifier::MAX_CHAIN_FILE_BYTES,
            path
        );
    }
    let content = tokio::fs::read(path)
        .await
        .with_context(|| format!("Failed to read chain file: {:?}", path))?;

    parse_chain_xml(&content)
}

/// Parse chain XML bytes into chain entries
fn parse_chain_xml(xml_bytes: &[u8]) -> Result<Vec<MhlChainEntry>> {
    super::verifier::parse_chain_for_append(xml_bytes)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::offload::hash_engine::HashAlgorithm;
    use crate::offload::mhl::{
        MhlAuthor, MhlCreatorInfo, MhlFileHash, MhlGeneration, MhlHashAction, MhlHashEntry,
        MhlProcessType,
    };
    use chrono::Utc;

    fn sample_generation() -> MhlGeneration {
        let now = chrono::DateTime::parse_from_rfc3339("2024-06-15T10:30:00+00:00")
            .unwrap()
            .with_timezone(&Utc);

        MhlGeneration {
            generation: 1,
            creation_date: now,
            creator_info: MhlCreatorInfo {
                tool_name: "ProofCat".to_string(),
                tool_version: "0.1.0".to_string(),
                hostname: Some("MacStudio.local".to_string()),
                location: Some("Stage 5, Burbank".to_string()),
                comment: Some("Card A offload".to_string()),
                authors: vec![MhlAuthor {
                    name: "John Smith".to_string(),
                    email: Some("john@example.com".to_string()),
                    phone: None,
                    role: Some("DIT".to_string()),
                }],
            },
            process_type: MhlProcessType::Transfer,
            root_content_hash: Some("0ea03b369a463d9d".to_string()),
            root_structure_hash: Some("7680e5f98f4a80fd".to_string()),
            ignore_patterns: vec![
                ".DS_Store".to_string(),
                "ascmhl".to_string(),
                "ascmhl/".to_string(),
            ],
            hash_entries: vec![
                MhlHashEntry {
                    path: "Clips/A002C006.mov".to_string(),
                    file_size: 1073741824,
                    last_modified: now,
                    hashes: vec![MhlFileHash {
                        algorithm: HashAlgorithm::XXH64,
                        hex_digest: "0ea03b369a463d9d".to_string(),
                        action: MhlHashAction::Original,
                        hash_date: now,
                    }],
                },
                MhlHashEntry {
                    path: "Clips/A002C007.mov".to_string(),
                    file_size: 536870912,
                    last_modified: now,
                    hashes: vec![
                        MhlFileHash {
                            algorithm: HashAlgorithm::XXH64,
                            hex_digest: "7680e5f98f4a80fd".to_string(),
                            action: MhlHashAction::Original,
                            hash_date: now,
                        },
                        MhlFileHash {
                            algorithm: HashAlgorithm::SHA256,
                            hex_digest: "a1b2c3d4e5f6".to_string(),
                            action: MhlHashAction::Original,
                            hash_date: now,
                        },
                    ],
                },
            ],
            directory_hashes: Vec::new(),
            hash_algorithm: HashAlgorithm::XXH64,
        }
    }

    #[test]
    fn test_generate_manifest_xml_structure() {
        let gen = sample_generation();
        let xml_bytes = generate_manifest_xml(&gen).unwrap();
        let xml_str = String::from_utf8(xml_bytes).unwrap();

        // Verify XML declaration
        assert!(xml_str.starts_with("<?xml version=\"1.0\" encoding=\"UTF-8\"?>"));

        // Verify namespace
        assert!(xml_str.contains("xmlns=\"urn:ASC:MHL:v2.0\""));
        assert!(xml_str.contains("version=\"2.0\""));

        // Verify creatorinfo
        assert!(xml_str.contains("<creatorinfo>"));
        assert!(xml_str.contains("<creationdate>"));
        assert!(xml_str.contains("<hostname>MacStudio.local</hostname>"));
        assert!(xml_str.contains("<tool version=\"0.1.0\">ProofCat</tool>"));
        assert!(xml_str.contains("<location>Stage 5, Burbank</location>"));
        assert!(xml_str.contains("<comment>Card A offload</comment>"));

        // Verify author
        assert!(
            xml_str.contains("<author email=\"john@example.com\" role=\"DIT\">John Smith</author>")
        );

        // Verify processinfo
        assert!(xml_str.contains("<processinfo>"));
        assert!(xml_str.contains("<process>transfer</process>"));
        assert!(xml_str.contains("<roothash>"));

        // Verify ignore patterns
        assert!(xml_str.contains("<ignore>"));
        assert!(xml_str.contains("<pattern>.DS_Store</pattern>"));
        assert!(xml_str.contains("<pattern>ascmhl</pattern>"));

        // Verify hash entries
        assert!(xml_str.contains("<hashes>"));
        assert!(xml_str.contains("Clips/A002C006.mov"));
        assert!(xml_str.contains("0ea03b369a463d9d"));
        assert!(xml_str.contains("action=\"original\""));
        assert!(xml_str.contains("size=\"1073741824\""));

        // Verify multi-algorithm entry
        assert!(xml_str.contains("Clips/A002C007.mov"));
        assert!(xml_str.contains("<xxh64"));
        assert!(!xml_str.contains("<sha256"));
    }

    #[test]
    fn creator_info_uses_the_asc_mhl_v2_xsd_shape_and_order() {
        let mut generation = sample_generation();
        generation.creator_info.location = Some("Stage 1".to_string());
        generation.creator_info.comment = Some("Camera original".to_string());

        let xml = String::from_utf8(generate_manifest_xml(&generation).unwrap()).unwrap();
        let author = xml.find("<author email=\"").unwrap();
        let location = xml.find("<location>").unwrap();
        let comment = xml.find("<comment>").unwrap();

        assert!(author < location && location < comment);
        assert!(xml.contains("role=\"DIT\""));
        assert!(xml.contains(">John Smith</author>"));
        assert!(!xml.contains("<author><name>"));
    }

    #[test]
    fn manifest_without_the_xsd_required_hostname_is_rejected() {
        let mut generation = sample_generation();
        generation.creator_info.hostname = None;

        let error = generate_manifest_xml(&generation).unwrap_err();
        assert!(error.to_string().contains("hostname"));
    }

    #[test]
    fn incomplete_root_hash_pair_is_rejected() {
        let mut generation = sample_generation();
        generation.root_structure_hash = None;

        let error = generate_manifest_xml(&generation).unwrap_err();
        assert!(error
            .to_string()
            .contains("root content and structure hashes"));
    }

    #[test]
    fn an_empty_generation_omits_the_optional_hashes_container() {
        let mut generation = sample_generation();
        generation.root_content_hash = None;
        generation.root_structure_hash = None;
        generation.hash_entries.clear();
        generation.directory_hashes.clear();

        let xml = String::from_utf8(generate_manifest_xml(&generation).unwrap()).unwrap();
        assert!(!xml.contains("<hashes>"));
    }

    #[test]
    fn file_hashes_are_written_in_asc_mhl_v2_xsd_order() {
        let mut generation = sample_generation();
        let now = generation.creation_date;
        generation.hash_entries = vec![MhlHashEntry {
            path: "clip.mov".to_string(),
            file_size: 42,
            last_modified: now,
            hashes: [
                HashAlgorithm::BLAKE3,
                HashAlgorithm::SHA256,
                HashAlgorithm::XXH64,
                HashAlgorithm::XXH3,
                HashAlgorithm::XXH128,
                HashAlgorithm::SHA1,
                HashAlgorithm::MD5,
                HashAlgorithm::C4,
            ]
            .into_iter()
            .map(|algorithm| MhlFileHash {
                algorithm,
                hex_digest: algorithm.to_string(),
                action: MhlHashAction::Original,
                hash_date: now,
            })
            .collect(),
        }];

        let xml = String::from_utf8(generate_manifest_xml(&generation).unwrap()).unwrap();
        let file_entry_start = xml.find("<path size=\"42\"").unwrap();
        let file_entry_end = file_entry_start + xml[file_entry_start..].find("</hash>").unwrap();
        let file_entry = &xml[file_entry_start..file_entry_end];
        let positions: Vec<usize> = ["<c4 ", "<md5 ", "<sha1 ", "<xxh128 ", "<xxh3 ", "<xxh64 "]
            .into_iter()
            .map(|element| file_entry.find(element).unwrap())
            .collect();

        assert!(positions.windows(2).all(|pair| pair[0] < pair[1]));
        assert!(!file_entry.contains("<blake3"));
        assert!(!file_entry.contains("<sha256"));
    }

    #[test]
    fn test_generate_chain_xml() {
        let chain = vec![
            MhlChainEntry {
                sequence_nr: 1,
                path: "0001_MediaRoot_2024-06-15_103000Z.mhl".to_string(),
                reference_hash: "abc123".to_string(),
            },
            MhlChainEntry {
                sequence_nr: 2,
                path: "0002_MediaRoot_2024-06-16_090000Z.mhl".to_string(),
                reference_hash: "def456".to_string(),
            },
        ];

        let xml_bytes = generate_chain_xml(&chain).unwrap();
        let xml_str = String::from_utf8(xml_bytes).unwrap();

        assert!(xml_str.contains("xmlns=\"urn:ASC:MHL:DIRECTORY:v2.0\""));
        assert!(xml_str.contains("sequencenr=\"1\""));
        assert!(xml_str.contains("sequencenr=\"2\""));
        assert!(xml_str.contains("0001_MediaRoot_2024-06-15_103000Z.mhl"));
        assert!(xml_str.contains("0002_MediaRoot_2024-06-16_090000Z.mhl"));
        assert!(xml_str.contains("<c4>abc123</c4>"));
        assert!(xml_str.contains("<c4>def456</c4>"));
    }

    #[test]
    fn test_chain_xml_roundtrip() {
        let original_chain = vec![
            MhlChainEntry {
                sequence_nr: 1,
                path: "0001_Card_A_2024-01-15_120000Z.mhl".to_string(),
                reference_hash: "aabbccdd11223344".to_string(),
            },
            MhlChainEntry {
                sequence_nr: 2,
                path: "0002_Card_A_2024-01-16_093000Z.mhl".to_string(),
                reference_hash: "eeff00112233aabb".to_string(),
            },
            MhlChainEntry {
                sequence_nr: 3,
                path: "0003_Card_A_2024-01-17_150000Z.mhl".to_string(),
                reference_hash: "deadbeefcafebabe".to_string(),
            },
        ];

        // Write → Parse → Compare
        let xml_bytes = generate_chain_xml(&original_chain).unwrap();
        let parsed = parse_chain_xml(&xml_bytes).unwrap();

        assert_eq!(parsed.len(), 3);
        for (orig, parsed) in original_chain.iter().zip(parsed.iter()) {
            assert_eq!(orig.sequence_nr, parsed.sequence_nr);
            assert_eq!(orig.path, parsed.path);
            assert_eq!(orig.reference_hash, parsed.reference_hash);
        }
    }

    #[test]
    fn append_loader_rejects_invalid_duplicate_and_foreign_chain_evidence() {
        for xml in [
            r#"<ascmhldirectory xmlns="urn:ASC:MHL:DIRECTORY:v2.0"><hashlist sequencenr="bad"><path>1.mhl</path><c4>c4abc</c4></hashlist></ascmhldirectory>"#,
            r#"<ascmhldirectory xmlns="urn:ASC:MHL:DIRECTORY:v2.0"><hashlist sequencenr="1"><path>1.mhl</path><c4>c4abc</c4></hashlist><hashlist sequencenr="1"><path>2.mhl</path><c4>c4def</c4></hashlist></ascmhldirectory>"#,
            r#"<ascmhldirectory xmlns="urn:not-asc-mhl"><hashlist sequencenr="1"><path>1.mhl</path><c4>c4abc</c4></hashlist></ascmhldirectory>"#,
        ] {
            assert!(parse_chain_xml(xml.as_bytes()).is_err());
        }
    }

    #[test]
    fn append_loader_does_not_relabel_legacy_sha256_as_c4() {
        let xml = br#"<ascmhldirectory xmlns="urn:ASC:MHL:DIRECTORY:v2.0">
            <hashlist sequencenr="1"><path>1.mhl</path><sha256>deadbeef</sha256></hashlist>
        </ascmhldirectory>"#;
        let error = parse_chain_xml(xml).unwrap_err();
        assert!(error.to_string().contains("legacy SHA-256"));
    }

    #[test]
    fn empty_chain_is_rejected_instead_of_writing_invalid_directory_xml() {
        let error = generate_chain_xml(&[]).unwrap_err();
        assert!(error.to_string().contains("at least one hashlist"));
    }

    #[test]
    fn test_chain_roundtrip_with_apostrophe_path() {
        let original = vec![MhlChainEntry {
            sequence_nr: 1,
            path: "0001_Day's_take.mhl".to_string(),
            reference_hash: "c4deadbeef".to_string(),
        }];
        let xml_bytes = generate_chain_xml(&original).unwrap();
        let parsed = parse_chain_xml(&xml_bytes).unwrap();
        assert_eq!(parsed.len(), 1);
        assert_eq!(parsed[0].sequence_nr, original[0].sequence_nr);
        assert_eq!(parsed[0].path, original[0].path);
        assert_eq!(parsed[0].reference_hash, original[0].reference_hash);
    }

    #[test]
    fn test_algorithm_xml_names() {
        assert_eq!(algorithm_to_xml_name(&HashAlgorithm::XXH64), "xxh64");
        assert_eq!(algorithm_to_xml_name(&HashAlgorithm::XXH3), "xxh3");
        assert_eq!(algorithm_to_xml_name(&HashAlgorithm::XXH128), "xxh128");
        assert_eq!(algorithm_to_xml_name(&HashAlgorithm::SHA256), "sha256");
        assert_eq!(algorithm_to_xml_name(&HashAlgorithm::MD5), "md5");
    }

    #[tokio::test]
    async fn test_write_and_read_chain_file() {
        let dir = tempfile::tempdir().unwrap();
        let chain_path = dir.path().join("ascmhl_chain.xml");

        let chain = vec![MhlChainEntry {
            sequence_nr: 1,
            path: "0001_test_2024-01-01_000000Z.mhl".to_string(),
            reference_hash: "test_hash_value".to_string(),
        }];

        // Write
        write_chain_file(&chain_path, &chain).await.unwrap();
        assert!(chain_path.exists());

        // Read back
        let parsed = parse_chain_file(&chain_path).await.unwrap();
        assert_eq!(parsed.len(), 1);
        assert_eq!(parsed[0].sequence_nr, 1);
        assert_eq!(parsed[0].path, "0001_test_2024-01-01_000000Z.mhl");
        assert_eq!(parsed[0].reference_hash, "test_hash_value");
    }

    #[tokio::test]
    async fn test_write_manifest_file() {
        let dir = tempfile::tempdir().unwrap();
        let manifest_path = dir.path().join("0001_test_2024-06-15_103000Z.mhl");

        let gen = sample_generation();
        write_manifest(&manifest_path, &gen).await.unwrap();

        assert!(manifest_path.exists());

        // Read back and verify it's valid XML
        let content = tokio::fs::read_to_string(&manifest_path).await.unwrap();
        assert!(content.starts_with("<?xml"));
        assert!(content.contains("<hashlist"));
        assert!(content.contains("</hashlist>"));
    }
}

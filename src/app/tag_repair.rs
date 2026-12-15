//! Detects and repairs tags whose text was saved in another encoding but labelled as Latin-1,
//! which makes it show up as gibberish:
//! - UTF-8 read as Latin-1, in any language: `CafÃ©` instead of `Café`. Valid UTF-8 almost
//!   never happens by accident, so this is always checked.
//! - A legacy codepage read as Latin-1: `»ÅÒÂ·Ò§` instead of `ปลายทาง` (Thai, Windows-874).
//!   The same bytes often decode cleanly in several codepages, so a scan either checks the
//!   one codepage the administrator picks, or tries them all and reports every plausible
//!   reading, suggesting one only when the file name confirms it or no other reading fits.
//!
//! Detection works on the strings already held by the collection index, so it does not read
//! any file. Repairing re-reads each file, recomputes the fixes from its own tag (a client
//! can never choose the text that gets written), backs the file up, and only then rewrites it.

use std::ops::RangeInclusive;
use std::path::{Component, Path, PathBuf};

use id3::{Frame, TagLike, Version};
use rand::rngs::SysRng;
use rand::TryRng;
use tokio::task::spawn_blocking;

use crate::app::{config, index, Error};
use crate::utils::{get_audio_format, AudioFormat};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Field {
	Title,
	Artist,
	AlbumArtist,
	Album,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Confidence {
	/// The text was valid UTF-8, or the corrected title also appears in the file name
	High,
	/// The text decodes cleanly in the chosen codepage but nothing else confirms it
	Medium,
}

/// Legacy codepages whose text can be told apart from real Latin-1 text. Latin-script
/// codepages (Central European, Turkish, Vietnamese...) are left out on purpose: their
/// gibberish looks just like valid Latin-1, so it cannot be detected safely.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LegacyEncoding {
	Thai,
	Cyrillic,
	Greek,
	Hebrew,
	Arabic,
	Japanese,
	ChineseSimplified,
	ChineseTraditional,
	Korean,
}

impl LegacyEncoding {
	/// Alphabetic scripts first: their checks are stricter, so their readings are likelier.
	pub const ALL: [LegacyEncoding; 9] = [
		LegacyEncoding::Thai,
		LegacyEncoding::Cyrillic,
		LegacyEncoding::Greek,
		LegacyEncoding::Hebrew,
		LegacyEncoding::Arabic,
		LegacyEncoding::Japanese,
		LegacyEncoding::ChineseSimplified,
		LegacyEncoding::ChineseTraditional,
		LegacyEncoding::Korean,
	];
}

/// What a scan looks for, besides text saved as UTF-8 (which is always checked)
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Detection {
	/// Only text saved as UTF-8
	Utf8Only,
	/// Text saved as UTF-8 or in this codepage
	Codepage(LegacyEncoding),
	/// Text saved as UTF-8 or in any supported codepage
	Auto,
}

const CJK_IDEOGRAPHS: [RangeInclusive<char>; 3] = [
	'\u{4E00}'..='\u{9FFF}',
	'\u{3400}'..='\u{4DBF}',
	'\u{F900}'..='\u{FAFF}',
];
/// CJK punctuation and full-width forms, shared by the East Asian codepages
const CJK_SYMBOLS: [RangeInclusive<char>; 2] = ['\u{3000}'..='\u{303F}', '\u{FF00}'..='\u{FFEF}'];

impl LegacyEncoding {
	fn encoding(self) -> &'static encoding_rs::Encoding {
		match self {
			LegacyEncoding::Thai => encoding_rs::WINDOWS_874,
			LegacyEncoding::Cyrillic => encoding_rs::WINDOWS_1251,
			LegacyEncoding::Greek => encoding_rs::WINDOWS_1253,
			LegacyEncoding::Hebrew => encoding_rs::WINDOWS_1255,
			LegacyEncoding::Arabic => encoding_rs::WINDOWS_1256,
			LegacyEncoding::Japanese => encoding_rs::SHIFT_JIS,
			LegacyEncoding::ChineseSimplified => encoding_rs::GBK,
			LegacyEncoding::ChineseTraditional => encoding_rs::BIG5,
			LegacyEncoding::Korean => encoding_rs::EUC_KR,
		}
	}

	/// Characters the decoded text may contain, besides ASCII and common punctuation
	#[allow(clippy::single_range_in_vec_init)]
	fn script(self) -> Vec<RangeInclusive<char>> {
		match self {
			LegacyEncoding::Thai => vec!['\u{0E01}'..='\u{0E5B}'],
			LegacyEncoding::Cyrillic => vec!['\u{0400}'..='\u{04FF}'],
			LegacyEncoding::Greek => vec!['\u{0370}'..='\u{03FF}'],
			LegacyEncoding::Hebrew => vec!['\u{0590}'..='\u{05FF}'],
			// Windows-1256 writes some Arabic with zero-width joiners and direction marks.
			LegacyEncoding::Arabic => vec!['\u{0600}'..='\u{06FF}', '\u{200C}'..='\u{200F}'],
			LegacyEncoding::Japanese => [
				vec!['\u{3040}'..='\u{30FF}'],
				CJK_IDEOGRAPHS.to_vec(),
				CJK_SYMBOLS.to_vec(),
			]
			.concat(),
			LegacyEncoding::ChineseSimplified | LegacyEncoding::ChineseTraditional => {
				[CJK_IDEOGRAPHS.to_vec(), CJK_SYMBOLS.to_vec()].concat()
			}
			LegacyEncoding::Korean => [
				vec![
					'\u{AC00}'..='\u{D7AF}',
					'\u{1100}'..='\u{11FF}',
					'\u{3130}'..='\u{318F}',
				],
				CJK_IDEOGRAPHS.to_vec(),
				CJK_SYMBOLS.to_vec(),
			]
			.concat(),
		}
	}

	/// Letters, at least one of which must appear: punctuation or digits alone prove nothing.
	#[allow(clippy::single_range_in_vec_init)]
	fn letters(self) -> Vec<RangeInclusive<char>> {
		match self {
			LegacyEncoding::Thai => vec!['\u{0E01}'..='\u{0E2E}'],
			LegacyEncoding::Cyrillic => vec!['\u{0400}'..='\u{04FF}'],
			LegacyEncoding::Greek => vec!['\u{0386}'..='\u{03CE}'],
			LegacyEncoding::Hebrew => vec!['\u{05D0}'..='\u{05EA}'],
			LegacyEncoding::Arabic => vec!['\u{0621}'..='\u{064A}'],
			// Half-width katakana (U+FF61-FF9F) do not count: in Shift_JIS they are the bytes
			// 0xA1-0xDF, which are also every common Latin-1 accented letter (`Ç` is `ﾇ`).
			LegacyEncoding::Japanese => {
				[vec!['\u{3041}'..='\u{30FA}'], CJK_IDEOGRAPHS.to_vec()].concat()
			}
			LegacyEncoding::ChineseSimplified | LegacyEncoding::ChineseTraditional => {
				CJK_IDEOGRAPHS.to_vec()
			}
			LegacyEncoding::Korean => vec!['\u{AC00}'..='\u{D7AF}'],
		}
	}

	/// Alphabetic scripts are written with spaces around Latin words. CJK text is not
	/// (`Bump of Chickenの曲`), so the rule against touching Latin letters does not apply.
	fn is_alphabetic(self) -> bool {
		!matches!(
			self,
			LegacyEncoding::Japanese
				| LegacyEncoding::ChineseSimplified
				| LegacyEncoding::ChineseTraditional
				| LegacyEncoding::Korean
		)
	}
}

/// Punctuation that legacy codepages commonly use besides the script itself
fn is_common_punctuation(c: char) -> bool {
	matches!(c, '\u{00A0}' | '«' | '»' | '€' | '№') || ('\u{2010}'..='\u{2027}').contains(&c)
}

fn in_ranges(c: char, ranges: &[RangeInclusive<char>]) -> bool {
	ranges.iter().any(|r| r.contains(&c))
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FieldFix {
	pub field: Field,
	pub current: String,
	pub proposed: String,
	/// The encoding the original bytes were decoded with, eg. `UTF-8` or `windows-874`
	pub decoded_as: &'static str,
}

/// One plausible reading of a song's broken tags
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Candidate {
	/// The legacy codepage this reading uses, or `None` when it only repairs UTF-8 text
	pub encoding: Option<LegacyEncoding>,
	pub confidence: Confidence,
	pub fixes: Vec<FieldFix>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TagIssue {
	pub path: PathBuf,
	/// Never empty
	pub candidates: Vec<Candidate>,
	/// Index of the candidate to use, unless the readings are too ambiguous to pick one
	pub suggested: Option<usize>,
}

/// Recovers text that was saved as UTF-8 or as `legacy`, but read as Latin-1. Returns the
/// corrected text and the encoding it was decoded with, or `None` when the text does not
/// look mislabelled (eg. real `Café`), which is always the safe answer.
pub fn fix_mojibake(text: &str, legacy: Option<LegacyEncoding>) -> Option<(String, &'static str)> {
	// Text read as Latin-1 has one character per byte, all below U+0100.
	if text.chars().any(|c| c as u32 > 0xFF) || text.is_ascii() {
		return None;
	}
	let bytes: Vec<u8> = text.chars().map(|c| c as u8).collect();

	if let Ok(utf8) = std::str::from_utf8(&bytes) {
		let has_control = utf8.chars().any(|c| ('\u{0080}'..='\u{009F}').contains(&c));
		if !has_control {
			return Some((utf8.to_owned(), "UTF-8"));
		}
	}

	let legacy = legacy?;
	let encoding = legacy.encoding();
	let decoded = encoding.decode_without_bom_handling_and_without_replacement(&bytes)?;

	let script = legacy.script();
	let only_expected_characters = decoded
		.chars()
		.all(|c| c.is_ascii() || is_common_punctuation(c) || in_ranges(c, &script));
	let has_letter = decoded.chars().any(|c| in_ranges(c, &legacy.letters()));
	// Latin-1 accents overlap with these scripts (`é` is also a Thai tone mark, `Ç` a Thai
	// letter, `й` in Cyrillic), so a single accented Latin word like `Café` must not match.
	let glued_to_latin = legacy.is_alphabetic() && {
		let chars: Vec<char> = decoded.chars().collect();
		let is_script = |c: char| in_ranges(c, &script);
		chars.windows(2).any(|w| {
			(w[0].is_ascii_alphanumeric() && is_script(w[1]))
				|| (is_script(w[0]) && w[1].is_ascii_alphanumeric())
		})
	};

	// Half-width katakana are written in runs of their own (`ｶﾞﾝﾀﾞﾑ 主題歌`), never jammed
	// against Latin letters or full-width kana and kanji. Latin-1 bytes read as Shift_JIS are.
	let misplaced_half_width = legacy == LegacyEncoding::Japanese && {
		let chars: Vec<char> = decoded.chars().collect();
		let is_half_width = |c: char| ('\u{FF61}'..='\u{FF9F}').contains(&c);
		let is_other = |c: char| c.is_ascii_alphanumeric() || in_ranges(c, &legacy.letters());
		chars.windows(2).any(|w| {
			(is_other(w[0]) && is_half_width(w[1])) || (is_half_width(w[0]) && is_other(w[1]))
		})
	};
	// In multi-byte codepages, one accented Latin letter can swallow the next ASCII letter
	// and come out as a single ideograph (`Ça` is `莂` in GBK): one character proves nothing.
	let enough_letters = legacy.is_alphabetic()
		|| decoded
			.chars()
			.filter(|c| in_ranges(*c, &legacy.letters()))
			.count()
			>= 2;
	let well_formed = legacy != LegacyEncoding::Thai || is_well_formed_thai(&decoded);

	(only_expected_characters
		&& has_letter
		&& enough_letters
		&& !glued_to_latin
		&& !misplaced_half_width
		&& well_formed)
		.then(|| (decoded.into_owned(), encoding.name()))
}

/// Thai vowel signs and tone marks are written above or below a consonant, at most two
/// at a time (`ที่`). Bytes from another codepage read as Windows-874 tend to break this,
/// eg. Cyrillic `Кино` comes out as one consonant carrying three marks.
fn is_well_formed_thai(text: &str) -> bool {
	let is_consonant = |c: char| ('\u{0E01}'..='\u{0E2E}').contains(&c);
	let is_mark = |c: char| {
		c == '\u{0E31}'
			|| ('\u{0E34}'..='\u{0E3A}').contains(&c)
			|| ('\u{0E47}'..='\u{0E4E}').contains(&c)
	};
	let mut marks_in_a_row = 0;
	let mut previous: Option<char> = None;
	for c in text.chars() {
		if is_mark(c) {
			let after_base = previous.is_some_and(|p| is_consonant(p) || is_mark(p));
			marks_in_a_row += 1;
			if !after_base || marks_in_a_row > 2 {
				return false;
			}
		} else {
			marks_in_a_row = 0;
		}
		previous = Some(c);
	}
	true
}

fn file_stem(path: &Path) -> String {
	path.file_stem()
		.map(|s| s.to_string_lossy().into_owned())
		.unwrap_or_default()
}

/// The fixes for one song's tags, reading broken text as UTF-8 or `legacy`
fn song_fixes(song: &index::Song, legacy: Option<LegacyEncoding>) -> Vec<FieldFix> {
	let mut fixes = Vec::new();
	let mut check = |field: Field, value: &str| {
		if let Some((proposed, decoded_as)) = fix_mojibake(value, legacy) {
			if proposed != value {
				fixes.push(FieldFix {
					field,
					current: value.to_owned(),
					proposed,
					decoded_as,
				});
			}
		}
	};

	if let Some(title) = &song.title {
		check(Field::Title, title);
	}
	for artist in &song.artists {
		check(Field::Artist, artist);
	}
	for artist in &song.album_artists {
		check(Field::AlbumArtist, artist);
	}
	if let Some(album) = &song.album {
		check(Field::Album, album);
	}
	fixes
}

/// Whether the file name contains a corrected title, which a wrong reading cannot produce
fn confirmed_by_file_name(fixes: &[FieldFix], stem: &str) -> bool {
	fixes
		.iter()
		.any(|f| f.field == Field::Title && !f.proposed.is_ascii() && stem.contains(&f.proposed))
}

/// Looks for repairable tags in one song.
pub fn inspect(song: &index::Song, detection: Detection) -> Option<TagIssue> {
	let legacy_options: Vec<LegacyEncoding> = match detection {
		Detection::Utf8Only => vec![],
		Detection::Codepage(e) => vec![e],
		Detection::Auto => LegacyEncoding::ALL.to_vec(),
	};

	let utf8_fixes = song_fixes(song, None);
	let mut candidates: Vec<Candidate> = Vec::new();
	if !utf8_fixes.is_empty() {
		candidates.push(Candidate {
			encoding: None,
			confidence: Confidence::High,
			fixes: utf8_fixes.clone(),
		});
	}
	for legacy in legacy_options {
		let fixes = song_fixes(song, Some(legacy));
		// A codepage that only repeats the UTF-8 fixes adds nothing.
		if fixes.len() > utf8_fixes.len() {
			candidates.push(Candidate {
				encoding: Some(legacy),
				confidence: Confidence::Medium,
				fixes,
			});
		}
	}

	// The right codepage decodes every broken field. A reading that only makes sense of some
	// of them is a coincidence.
	let most_fixes = candidates.iter().map(|c| c.fixes.len()).max()?;
	candidates.retain(|c| c.fixes.len() == most_fixes);

	let stem = file_stem(&song.virtual_path);
	for candidate in &mut candidates {
		if candidate.encoding.is_some() && confirmed_by_file_name(&candidate.fixes, &stem) {
			candidate.confidence = Confidence::High;
		}
	}

	let suggested = candidates
		.iter()
		.position(|c| c.confidence == Confidence::High)
		.or((candidates.len() == 1).then_some(0));

	Some(TagIssue {
		path: song.virtual_path.clone(),
		candidates,
		suggested,
	})
}

/// Scans the whole library for repairable tags.
pub async fn scan(
	index_manager: &index::Manager,
	detection: Detection,
) -> Result<Vec<TagIssue>, Error> {
	let paths = index_manager.flatten(PathBuf::new()).await?;
	let mut issues = Vec::new();
	for chunk in paths.chunks(500) {
		for song in index_manager.get_songs(chunk.to_vec()).await {
			if let Some(issue) = song.ok().and_then(|s| inspect(&s, detection)) {
				issues.push(issue);
			}
		}
	}
	Ok(issues)
}

// Repairing files

/// The ID3 frames Polaris reads each field from (see `formats::read_id3_from_file`).
const FRAMES: [(&str, Field); 4] = [
	("TIT2", Field::Title),
	("TPE1", Field::Artist),
	("TPE2", Field::AlbumArtist),
	("TALB", Field::Album),
];

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RepairStatus {
	/// Dry run: these fixes would be written
	WouldFix,
	/// The fixes were written (a backup of the original file was kept)
	Fixed,
	/// The file's tag has nothing to repair
	NothingToFix,
	/// Only MP3 files can be repaired
	Unsupported,
	/// Nothing was changed
	Failed(String),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FileRepair {
	pub path: PathBuf,
	pub status: RepairStatus,
	pub fixes: Vec<FieldFix>,
	/// Where the original file was copied to (only when `status` is `Fixed`)
	pub backup_path: Option<PathBuf>,
}

#[derive(Clone)]
pub struct Manager {
	config_manager: config::Manager,
	backup_dir: PathBuf,
}

impl Manager {
	pub fn new(config_manager: config::Manager, backup_dir: PathBuf) -> Self {
		Self {
			config_manager,
			backup_dir,
		}
	}

	/// Repairs the tags of the given songs (virtual paths), each read with its own legacy
	/// codepage, or only as UTF-8 when it has none. With `dry_run`, only reports what would
	/// change. Each file is handled on its own: one failure does not stop the others.
	pub async fn repair(
		&self,
		files: Vec<(PathBuf, Option<LegacyEncoding>)>,
		dry_run: bool,
	) -> Vec<FileRepair> {
		let (virtual_paths, encodings): (Vec<PathBuf>, Vec<Option<LegacyEncoding>>) =
			files.into_iter().unzip();
		let real_paths = self
			.config_manager
			.resolve_virtual_paths(&virtual_paths)
			.await;
		// One folder per run, so that repeated runs never overwrite an earlier backup.
		let run_dir = self.backup_dir.join(
			chrono::DateTime::<chrono::Utc>::from(std::time::SystemTime::now())
				.format("%Y%m%dT%H%M%S%.3fZ")
				.to_string(),
		);

		spawn_blocking(move || {
			virtual_paths
				.into_iter()
				.zip(real_paths)
				.zip(encodings)
				.map(|((virtual_path, real_path), legacy)| {
					let result = match real_path {
						Ok(real_path) => {
							repair_file(&virtual_path, &real_path, &run_dir, legacy, dry_run)
						}
						Err(_) => failed(&virtual_path, "File not found"),
					};
					if let RepairStatus::Failed(reason) = &result.status {
						log::warn!("Could not repair tags of {:?}: {reason}", result.path);
					}
					result
				})
				.collect()
		})
		.await
		.unwrap_or_default()
	}
}

fn failed(virtual_path: &Path, reason: impl Into<String>) -> FileRepair {
	FileRepair {
		path: virtual_path.to_owned(),
		status: RepairStatus::Failed(reason.into()),
		fixes: Vec::new(),
		backup_path: None,
	}
}

/// Computes the fixes for an ID3 tag, and the tag with those fixes applied.
fn plan_fixes(tag: &id3::Tag, legacy: Option<LegacyEncoding>) -> (id3::Tag, Vec<FieldFix>) {
	let mut fixed_tag = tag.clone();
	let mut fixes = Vec::new();
	for (frame_id, field) in FRAMES {
		let Some(values) = tag
			.get(frame_id)
			.and_then(|f| f.content().text_values())
			.map(|v| v.map(str::to_owned).collect::<Vec<_>>())
		else {
			continue;
		};
		let mut changed = false;
		let new_values: Vec<String> = values
			.iter()
			.map(|value| match fix_mojibake(value, legacy) {
				Some((proposed, decoded_as)) if &proposed != value => {
					fixes.push(FieldFix {
						field,
						current: value.clone(),
						proposed: proposed.clone(),
						decoded_as,
					});
					changed = true;
					proposed
				}
				_ => value.clone(),
			})
			.collect();
		if changed {
			// A new frame has no explicit encoding, so it is written as UTF-16 (ID3v2.3) or
			// UTF-8 (ID3v2.4) instead of Latin-1. Multiple values are separated by NUL.
			fixed_tag.add_frame(Frame::text(frame_id, new_values.join("\0")));
		}
	}
	(fixed_tag, fixes)
}

fn repair_file(
	virtual_path: &Path,
	real_path: &Path,
	run_dir: &Path,
	legacy: Option<LegacyEncoding>,
	dry_run: bool,
) -> FileRepair {
	if virtual_path
		.components()
		.any(|c| !matches!(c, Component::Normal(_)))
	{
		return failed(virtual_path, "Invalid path");
	}
	if get_audio_format(real_path) != Some(AudioFormat::MP3) {
		return FileRepair {
			status: RepairStatus::Unsupported,
			..failed(virtual_path, "")
		};
	}
	if !real_path.is_file() {
		return failed(virtual_path, "File not found");
	}

	// A tag that only partially decodes would lose its unreadable frames if rewritten.
	let tag = match id3::Tag::read_from_path(real_path) {
		Ok(tag) => tag,
		Err(e) if matches!(e.kind, id3::ErrorKind::NoTag) => {
			return FileRepair {
				status: RepairStatus::NothingToFix,
				..failed(virtual_path, "")
			};
		}
		Err(e) => return failed(virtual_path, format!("Could not read the tag: {e}")),
	};

	let (fixed_tag, fixes) = plan_fixes(&tag, legacy);
	let mut report = FileRepair {
		path: virtual_path.to_owned(),
		status: RepairStatus::NothingToFix,
		fixes,
		backup_path: None,
	};
	if report.fixes.is_empty() {
		return report;
	}
	if dry_run {
		report.status = RepairStatus::WouldFix;
		return report;
	}

	// Keep the tag version so players that only understand ID3v2.3 keep working. ID3v2.2
	// cannot be written, so it is upgraded to ID3v2.3.
	let version = match tag.version() {
		Version::Id3v24 => Version::Id3v24,
		_ => Version::Id3v23,
	};

	match write_fixed_tag(real_path, &run_dir.join(virtual_path), &fixed_tag, version) {
		Ok(backup_path) => {
			report.status = RepairStatus::Fixed;
			report.backup_path = Some(backup_path);
		}
		Err(reason) => {
			report.status = RepairStatus::Failed(reason);
		}
	}
	report
}

/// Backs up `real_path`, then replaces it with a copy carrying `tag`. The original is only
/// replaced once the copy has been written and read back successfully.
fn write_fixed_tag(
	real_path: &Path,
	backup_path: &Path,
	tag: &id3::Tag,
	version: Version,
) -> Result<PathBuf, String> {
	// Replacing a link with a regular file would break it, and its target may be anywhere.
	let is_link = std::fs::symlink_metadata(real_path)
		.map(|m| m.file_type().is_symlink())
		.map_err(|e| format!("Could not read the file: {e}"))?;
	if is_link {
		return Err("The file is a symbolic link".to_owned());
	}

	if let Some(parent) = backup_path.parent() {
		std::fs::create_dir_all(parent)
			.map_err(|e| format!("Could not create backup folder: {e}"))?;
	}
	copy_to_new_file(real_path, backup_path)
		.map_err(|e| format!("Could not back up the file: {e}"))?;

	let file_name = real_path
		.file_name()
		.map(|n| n.to_string_lossy().into_owned())
		.unwrap_or_default();
	let mut suffix = [0u8; 8];
	SysRng
		.try_fill_bytes(&mut suffix)
		.map_err(|_| "No randomness available for a temporary file name".to_owned())?;
	let suffix: String = suffix.iter().map(|b| format!("{b:02x}")).collect();
	let temp_path = real_path.with_file_name(format!(".{file_name}.{suffix}.polaris-retag.tmp"));

	let result = (|| {
		copy_to_new_file(real_path, &temp_path)
			.map_err(|e| format!("Could not copy the file: {e}"))?;
		tag.write_to_path(&temp_path, version)
			.map_err(|e| format!("Could not write the tag: {e}"))?;

		let written = id3::Tag::read_from_path(&temp_path)
			.map_err(|e| format!("Could not read back the new tag: {e}"))?;
		for (frame_id, _) in FRAMES {
			let text = |t: &id3::Tag| {
				t.get(frame_id)
					.and_then(|f| f.content().text().map(str::to_owned))
			};
			if text(&written) != text(tag) {
				return Err(format!(
					"The new tag did not read back correctly ({frame_id})"
				));
			}
		}

		std::fs::rename(&temp_path, real_path)
			.map_err(|e| format!("Could not replace the file: {e}"))
	})();

	if result.is_err() {
		let _ = std::fs::remove_file(&temp_path);
	}
	result.map(|_| backup_path.to_owned())
}

/// Copies `source` to `destination`, which must not exist yet. Unlike `std::fs::copy`, this
/// never writes through a file or link that someone else placed at `destination`.
fn copy_to_new_file(source: &Path, destination: &Path) -> std::io::Result<()> {
	let mut input = std::fs::File::open(source)?;
	let mut output = std::fs::OpenOptions::new()
		.write(true)
		.create_new(true)
		.open(destination)?;
	std::io::copy(&mut input, &mut output)?;
	output.set_permissions(input.metadata()?.permissions())?;
	output.sync_all()
}

#[cfg(test)]
mod test {
	use super::*;

	#[cfg(unix)]
	#[test]
	fn copy_to_new_file_never_writes_through_a_link() {
		let dir = crate::test::prepare_test_directory("tag_repair_copy_to_new_file");
		let source = dir.join("source.mp3");
		let victim = dir.join("victim.txt");
		let planted = dir.join("planted.tmp");
		std::fs::write(&source, b"song").unwrap();
		std::fs::write(&victim, b"precious").unwrap();
		std::os::unix::fs::symlink(&victim, &planted).unwrap();

		assert!(copy_to_new_file(&source, &planted).is_err());
		assert_eq!(std::fs::read(&victim).unwrap(), b"precious");

		let fresh = dir.join("fresh.mp3");
		copy_to_new_file(&source, &fresh).unwrap();
		assert_eq!(std::fs::read(&fresh).unwrap(), b"song");
	}

	#[cfg(unix)]
	#[test]
	fn write_fixed_tag_refuses_links() {
		let dir = crate::test::prepare_test_directory("tag_repair_refuses_links");
		let target = dir.join("target.mp3");
		let link = dir.join("link.mp3");
		std::fs::write(&target, b"song").unwrap();
		std::os::unix::fs::symlink(&target, &link).unwrap();

		let result = write_fixed_tag(
			&link,
			&dir.join("backup.mp3"),
			&id3::Tag::new(),
			Version::Id3v23,
		);
		assert!(result.unwrap_err().contains("symbolic link"));
		assert_eq!(std::fs::read(&target).unwrap(), b"song");
		assert!(!dir.join("backup.mp3").exists());
	}

	const THAI: Option<LegacyEncoding> = Some(LegacyEncoding::Thai);
	/// Titles from a real library
	const THAI_TITLES: [&str; 6] = [
		"ปลายทาง",
		"ท่านผู้ชม",
		"ยิ่งรู้ยิ่งไม่เข้าใจ",
		"แค่หลับตา",
		"คนมีตังค์",
		"แสงแรก",
	];

	/// What a reader shows when `text`, saved in `encoding`, is read as Latin-1
	fn garble(text: &str, encoding: &'static encoding_rs::Encoding) -> String {
		let (bytes, _, unmappable) = encoding.encode(text);
		assert!(!unmappable);
		bytes.iter().map(|b| *b as char).collect()
	}

	fn fixed(text: &str, legacy: Option<LegacyEncoding>) -> Option<String> {
		fix_mojibake(text, legacy).map(|(t, _)| t)
	}

	#[test]
	fn fixes_thai_titles_read_as_latin1() {
		// Real values from a library: the bytes of "ปลายทาง" read as ISO-8859-1.
		assert_eq!(
			fixed("\u{bb}\u{c5}\u{d2}\u{c2}\u{b7}\u{d2}\u{a7}", THAI).as_deref(),
			Some("ปลายทาง")
		);
		assert_eq!(
			fixed(
				"\u{b7}\u{e8}\u{d2}\u{b9}\u{bc}\u{d9}\u{e9}\u{aa}\u{c1}",
				THAI
			)
			.as_deref(),
			Some("ท่านผู้ชม")
		);
		assert_eq!(
			fix_mojibake("\u{bb}\u{c5}\u{d2}\u{c2}", THAI).map(|(_, e)| e),
			Some("windows-874")
		);
	}

	#[test]
	fn keeps_ascii_around_thai() {
		assert_eq!(
			fixed("Live \u{bb}\u{c5}\u{d2}\u{c2}", THAI).as_deref(),
			Some("Live ปลาย")
		);
	}

	#[test]
	fn fixes_each_supported_codepage() {
		let cases = [
			(LegacyEncoding::Thai, encoding_rs::WINDOWS_874, "ปลายทาง"),
			(LegacyEncoding::Thai, encoding_rs::WINDOWS_874, "ที่สุดของหัวใจ"),
			(
				LegacyEncoding::Thai,
				encoding_rs::WINDOWS_874,
				"ยิ่งรู้ยิ่งไม่เข้าใจ",
			),
			(LegacyEncoding::Thai, encoding_rs::WINDOWS_874, "คนมีตังค์"),
			(LegacyEncoding::Japanese, encoding_rs::SHIFT_JIS, "ｱｲｳ 東京"),
			(
				LegacyEncoding::Cyrillic,
				encoding_rs::WINDOWS_1251,
				"Кино - Группа крови",
			),
			(
				LegacyEncoding::Greek,
				encoding_rs::WINDOWS_1253,
				"Σαββατοβραδο",
			),
			(LegacyEncoding::Hebrew, encoding_rs::WINDOWS_1255, "שלום"),
			(
				LegacyEncoding::Arabic,
				encoding_rs::WINDOWS_1256,
				"أم كلثوم",
			),
			(
				LegacyEncoding::Japanese,
				encoding_rs::SHIFT_JIS,
				"ピクニック (Remix)",
			),
			(
				LegacyEncoding::Japanese,
				encoding_rs::SHIFT_JIS,
				"Bump of Chickenの天体観測",
			),
			(
				LegacyEncoding::ChineseSimplified,
				encoding_rs::GBK,
				"月亮代表我的心",
			),
			(
				LegacyEncoding::ChineseTraditional,
				encoding_rs::BIG5,
				"月亮代表我的心",
			),
			(LegacyEncoding::Korean, encoding_rs::EUC_KR, "강남스타일"),
		];
		for (legacy, encoding, text) in cases {
			let garbled = garble(text, encoding);
			assert_ne!(garbled, text);
			assert_eq!(
				fix_mojibake(&garbled, Some(legacy)),
				Some((text.to_owned(), encoding.name())),
				"{legacy:?} {text}"
			);
		}
	}

	#[test]
	fn fixes_utf8_read_as_latin1_in_any_language() {
		for text in [
			"Café del Mar",
			"Sigur Rós",
			"ปลายทาง",
			"Кино",
			"ピクニック",
			"강남스타일",
		] {
			let garbled = garble(text, encoding_rs::UTF_8);
			for legacy in [None, THAI, Some(LegacyEncoding::Japanese)] {
				assert_eq!(
					fix_mojibake(&garbled, legacy),
					Some((text.to_owned(), "UTF-8")),
					"{text}"
				);
			}
		}
	}

	#[test]
	fn legacy_codepages_need_to_be_chosen() {
		let garbled = garble("Кино", encoding_rs::WINDOWS_1251);
		assert_eq!(fixed(&garbled, None), None);
		assert_eq!(fixed(&garbled, THAI), None);
	}

	#[test]
	fn thai_text_is_not_mistaken_for_japanese() {
		// Every byte of the first title is also a half-width katakana in Shift_JIS, and the
		// album comes out as half-width katakana mixed with kanji.
		for thai in [
			"ปลายทาง",
			"ท่านผู้ชม",
			"ยิ่งรู้ยิ่งไม่เข้าใจ",
			"แค่หลับตา",
			"คนมีตังค์",
			"แสงแรก",
		] {
			let garbled = garble(thai, encoding_rs::WINDOWS_874);
			assert_eq!(
				fixed(&garbled, Some(LegacyEncoding::Japanese)),
				None,
				"{thai}"
			);
		}
	}

	#[test]
	fn wrong_chinese_or_korean_guesses_are_never_high_confidence() {
		// Nearly any run of high bytes is valid GBK, Big5 or EUC-KR, so Thai bytes can come
		// out as meaningless Chinese or Korean. That cannot be told apart from real text
		// without a dictionary: such a guess must never be picked without the admin's review.
		for thai in THAI_TITLES {
			let garbled = garble(thai, encoding_rs::WINDOWS_874);
			let path = format!("m/01 - {thai}.mp3");
			for legacy in [
				LegacyEncoding::ChineseSimplified,
				LegacyEncoding::ChineseTraditional,
				LegacyEncoding::Korean,
			] {
				if let Some(issue) = inspect(&song(&path, &garbled), Detection::Codepage(legacy)) {
					assert_eq!(
						issue.candidates[0].confidence,
						Confidence::Medium,
						"{thai} as {legacy:?}"
					);
				}
			}
		}
	}

	#[test]
	fn leaves_real_latin1_text_alone() {
		let latin1 = [
			"Café",
			"Ça va",
			"El Niño",
			"Ünïcödé",
			"Motörhead",
			"Beyoncé - Déjà Vu",
			"Sigur Rós",
		];
		let all = [
			LegacyEncoding::Thai,
			LegacyEncoding::Cyrillic,
			LegacyEncoding::Greek,
			LegacyEncoding::Hebrew,
			LegacyEncoding::Arabic,
			LegacyEncoding::Japanese,
			LegacyEncoding::ChineseSimplified,
			LegacyEncoding::ChineseTraditional,
			LegacyEncoding::Korean,
		];
		for text in latin1 {
			assert_eq!(fixed(text, None), None, "{text}");
			for legacy in all {
				assert_eq!(fixed(text, Some(legacy)), None, "{text} as {legacy:?}");
			}
		}
	}

	#[test]
	fn leaves_correct_text_alone() {
		for legacy in [None, THAI, Some(LegacyEncoding::Japanese)] {
			for text in ["BodySlam", "ปลายทาง", "Кино", "ピクニック", ""] {
				assert_eq!(fixed(text, legacy), None, "{text}");
			}
		}
	}

	fn song(path: &str, title: &str) -> index::Song {
		index::Song {
			virtual_path: PathBuf::from(path),
			title: Some(title.to_owned()),
			artists: vec!["BodySlam".to_owned()],
			..Default::default()
		}
	}

	const THAI_DETECTION: Detection = Detection::Codepage(LegacyEncoding::Thai);

	#[test]
	fn filename_match_gives_high_confidence() {
		let issue = inspect(
			&song(
				"m/06-BodySlam -ปลายทาง.mp3",
				&garble("ปลายทาง", encoding_rs::WINDOWS_874),
			),
			THAI_DETECTION,
		)
		.unwrap();
		assert_eq!(issue.suggested, Some(0));
		assert_eq!(issue.candidates[0].confidence, Confidence::High);
		assert_eq!(issue.candidates[0].fixes.len(), 1);
		assert_eq!(issue.candidates[0].fixes[0].proposed, "ปลายทาง");
	}

	#[test]
	fn no_filename_match_gives_medium_confidence() {
		let issue = inspect(
			&song("m/track06.mp3", &garble("ปลาย", encoding_rs::WINDOWS_874)),
			THAI_DETECTION,
		)
		.unwrap();
		assert_eq!(issue.candidates[0].confidence, Confidence::Medium);
		// With a single codepage there is a single reading: it is the one to use.
		assert_eq!(issue.suggested, Some(0));
	}

	#[test]
	fn utf8_fixes_give_high_confidence() {
		for detection in [Detection::Utf8Only, THAI_DETECTION, Detection::Auto] {
			let issue = inspect(
				&song("m/track06.mp3", &garble("Café", encoding_rs::UTF_8)),
				detection,
			)
			.unwrap();
			assert_eq!(issue.candidates.len(), 1, "{detection:?}");
			assert_eq!(issue.candidates[0].encoding, None);
			assert_eq!(issue.candidates[0].confidence, Confidence::High);
			assert_eq!(issue.candidates[0].fixes[0].proposed, "Café");
			assert_eq!(issue.suggested, Some(0));
		}
	}

	#[test]
	fn healthy_songs_have_no_issue() {
		for detection in [Detection::Utf8Only, THAI_DETECTION, Detection::Auto] {
			assert!(inspect(&song("m/a.mp3", "ปลายทาง"), detection).is_none());
			assert!(inspect(&song("m/a.mp3", "Hello"), detection).is_none());
			assert!(inspect(&song("m/a.mp3", "Café"), detection).is_none());
		}
	}

	#[test]
	fn legacy_codepages_are_not_checked_without_being_asked() {
		let garbled = garble("ปลายทาง", encoding_rs::WINDOWS_874);
		assert!(inspect(&song("m/06 - ปลายทาง.mp3", &garbled), Detection::Utf8Only).is_none());
	}

	#[test]
	fn auto_suggests_the_reading_the_file_name_confirms() {
		for thai in THAI_TITLES {
			let garbled = garble(thai, encoding_rs::WINDOWS_874);
			let issue = inspect(
				&song(&format!("m/01-Bodyslam - {thai}.mp3"), &garbled),
				Detection::Auto,
			)
			.unwrap();
			let suggested = &issue.candidates[issue.suggested.expect(thai)];
			assert_eq!(suggested.encoding, Some(LegacyEncoding::Thai), "{thai}");
			assert_eq!(suggested.confidence, Confidence::High);
			assert_eq!(suggested.fixes[0].proposed, thai);
			// Other readings may be listed, but never as confident.
			for other in issue
				.candidates
				.iter()
				.filter(|c| c.encoding != Some(LegacyEncoding::Thai))
			{
				assert_eq!(other.confidence, Confidence::Medium, "{thai}: {other:?}");
			}
		}
	}

	#[test]
	fn auto_finds_each_codepage() {
		let cases = [
			(
				LegacyEncoding::Cyrillic,
				encoding_rs::WINDOWS_1251,
				"Группа крови",
			),
			(
				LegacyEncoding::Greek,
				encoding_rs::WINDOWS_1253,
				"Σαββατοβραδο",
			),
			(
				LegacyEncoding::Japanese,
				encoding_rs::SHIFT_JIS,
				"ピクニック",
			),
			(LegacyEncoding::Korean, encoding_rs::EUC_KR, "강남스타일"),
		];
		for (legacy, encoding, text) in cases {
			let garbled = garble(text, encoding);
			let issue = inspect(
				&song(&format!("m/01 - {text}.mp3"), &garbled),
				Detection::Auto,
			)
			.unwrap();
			let suggested = &issue.candidates[issue.suggested.expect(text)];
			assert_eq!(suggested.encoding, Some(legacy), "{text}");
			assert_eq!(suggested.fixes[0].proposed, text);
		}
	}

	#[test]
	fn auto_leaves_the_choice_to_the_admin_when_ambiguous() {
		// Nothing in the file name, and the bytes read as Thai and as Chinese or Korean alike
		let garbled = garble("ยิ่งรู้ยิ่งไม่เข้าใจ", encoding_rs::WINDOWS_874);
		let issue = inspect(&song("m/track04.mp3", &garbled), Detection::Auto).unwrap();
		assert!(issue.candidates.len() > 1, "{:?}", issue.candidates);
		assert!(issue
			.candidates
			.iter()
			.any(|c| c.encoding == Some(LegacyEncoding::Thai)));
		assert_eq!(issue.suggested, None);
		assert!(issue
			.candidates
			.iter()
			.all(|c| c.confidence == Confidence::Medium));
	}

	#[test]
	fn auto_prefers_readings_that_decode_every_field() {
		// Title and album are both Thai: a codepage that only makes sense of one is dropped.
		let mut thai_song = song(
			"m/track04.mp3",
			&garble("ปลายทาง", encoding_rs::WINDOWS_874),
		);
		thai_song.album = Some(garble("ท่านผู้ชม", encoding_rs::WINDOWS_874));
		let issue = inspect(&thai_song, Detection::Auto).unwrap();
		assert!(
			issue.candidates.iter().all(|c| c.fixes.len() == 2),
			"{:?}",
			issue.candidates
		);
		assert!(issue
			.candidates
			.iter()
			.any(|c| c.encoding == Some(LegacyEncoding::Thai)));
	}
}

//! Initial appearance for a newly painted arrangement scene.
//!
//! Hosts choose once at capture and retain the result through preview and commit.
use hex_project::{ElementColor, Project};
use std::hash::BuildHasher;

pub fn new_marker(project: &Project) -> (String, ElementColor) {
    let ticket = std::collections::hash_map::RandomState::new()
        .hash_one(project.arrangement_sections().len());
    let color =
        ElementColor::TRACK_CHOICES[(ticket % ElementColor::TRACK_CHOICES.len() as u64) as usize];
    let mut occupied = [false; hex_project::MAX_ARRANGEMENT_SECTIONS + 1];
    for scene in project.arrangement_sections() {
        if let Some(number) = scene.name().strip_prefix("scene ")
            && number.starts_with(|digit| ('1'..='9').contains(&digit))
            && let Ok(number) = number.parse::<usize>()
            && let Some(slot) = occupied.get_mut(number - 1)
        {
            *slot = true;
        }
    }
    let number = 1 + occupied
        .iter()
        .position(|&slot| !slot)
        .unwrap_or(hex_project::MAX_ARRANGEMENT_SECTIONS);
    (format!("scene {number}"), color)
}

#[cfg(test)]
mod tests {
    use super::*;
    use hex_project::{BeatTime, Command, Editor};

    #[test]
    fn chooses_first_unused_name_and_a_palette_color() {
        let mut editor = Editor::new(Project::new(48_000).unwrap(), 4).unwrap();
        for (name, start) in [
            ("scene 1", 0),
            ("scene 3", 2),
            ("section 2", 4),
            ("scene 02", 6),
        ] {
            editor
                .execute(Command::from(
                    hex_project::SectionCommand::AddArrangementSection {
                        name: name.into(),
                        color: ElementColor::Cyan,
                        start: BeatTime::from_quarters(start).unwrap(),
                        end: BeatTime::from_quarters(start + 1).unwrap(),
                    },
                ))
                .unwrap();
        }
        let before = editor.project().snapshot();
        let (name, color) = new_marker(editor.project());
        assert_eq!(name, "scene 2");
        assert!(ElementColor::TRACK_CHOICES.contains(&color));
        assert_eq!(editor.project().snapshot(), before);
    }
}

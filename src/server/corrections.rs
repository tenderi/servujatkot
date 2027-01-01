//! Slot overrides are presentation state only. Never edit the feed or recordings.
use crate::dota::{
    broadcast::Lang,
    gsi::{Draft, TeamDraft},
    heroes,
    players::{PickedBy, Player},
};
use maud::{Markup, html};
use std::collections::HashMap;

#[derive(Default)]
pub(super) struct Corrections {
    pub radiant: Side,
    pub dire: Side,
}

#[derive(Default)]
pub(super) struct Side {
    picks: [String; 5],
    bans: [String; 7],
    names: [String; 5],
}

fn hero(name: &str) -> Option<&'static heroes::Hero> {
    heroes::by_class(name).or_else(|| heroes::by_name(name))
}

impl Corrections {
    pub fn parse(fields: &HashMap<String, String>, l: Lang) -> Result<Self, String> {
        let mut out = Self::default();
        for (prefix, side) in [("radiant", &mut out.radiant), ("dire", &mut out.dire)] {
            for (kind, slots) in [
                ("pick", &mut side.picks[..]),
                ("ban", &mut side.bans[..]),
                ("player", &mut side.names[..]),
            ] {
                for (i, slot) in slots.iter_mut().enumerate() {
                    let key = format!("{prefix}_{kind}_{i}");
                    let Some(value) = fields.get(&key) else {
                        continue;
                    };
                    let value = value.trim();
                    if value.len() > 128 {
                        return Err(format!("{} {key}", l.t("Too long", "Liian pitkä")));
                    }
                    if kind != "player"
                        && !value.is_empty()
                        && value != "-"
                        && hero(value).is_none()
                    {
                        if l == Lang::Fi {
                            return Err(format!(
                                "Tuntematon sankari · {prefix} · {} {} · {value}",
                                if kind == "pick" { "valinta" } else { "bänni" },
                                i + 1
                            ));
                        }
                        return Err(format!(
                            "Unknown hero in {prefix} {kind} {}: {value}",
                            i + 1
                        ));
                    }
                    *slot = value.to_owned();
                }
            }
        }
        Ok(out)
    }

    pub fn apply(&self, draft: &mut Option<Draft>) {
        for (radiant, overrides) in [(true, &self.radiant), (false, &self.dire)] {
            for (pick, slots) in [(true, &overrides.picks[..]), (false, &overrides.bans[..])] {
                for (i, name) in slots
                    .iter()
                    .enumerate()
                    .filter(|(_, name)| !name.is_empty())
                {
                    let d = draft.get_or_insert_default();
                    let team = if radiant { &mut d.radiant } else { &mut d.dire };
                    let target = if pick {
                        &mut team.picks
                    } else {
                        &mut team.bans
                    };
                    target.resize(slots.len(), None);
                    target[i] = if name == "-" { None } else { hero(name) };
                }
            }
        }
    }

    pub fn form(&self, l: Lang) -> Markup {
        html! {
            details {
                summary { (l.t("Correct picks, bans and players","Korjaa valintoja, bännejä ja pelaajia")) }
                p { (l.t("Blank follows Dota. Enter a hyphen (-) to hide a slot or player. Changes stay until cleared or reset.","Tyhjä kenttä seuraa peliä. Viiva (-) piilottaa sankarin tai pelaajan. Korjaukset säilyvät nollaukseen asti.")) }
                datalist id="heroes" {
                    @for h in heroes::all() {option value=(h.name) {}}
                }
                form method="post" action="/control/draft" class="corrections" {
                    @for (prefix,side) in [("radiant",&self.radiant),("dire",&self.dire)] {
                        fieldset {
                            legend { (prefix) }
                            @for (i,pick) in side.picks.iter().enumerate() {
                                label { (l.t("Pick ","Valinta ")) (i+1)
                                    input list="heroes" name=(format!("{prefix}_pick_{i}")) value=(pick) placeholder=(l.t("Hero","Sankari")) maxlength="64";
                                    input aria-label=(format!("{prefix} {} {}",l.t("player","pelaaja"),i+1)) name=(format!("{prefix}_player_{i}")) value=(side.names[i]) placeholder=(l.t("Player","Pelaaja")) maxlength="32";
                                }
                            }
                            @for (i,ban) in side.bans.iter().enumerate() {
                                label { (l.t("Ban ","Bänni ")) (i+1)
                                    input list="heroes" name=(format!("{prefix}_ban_{i}")) value=(ban) placeholder=(l.t("Hero","Sankari")) maxlength="64";
                                }
                            }
                        }
                    }
                    button { (l.t("Apply corrections","Tallenna korjaukset")) }
                }
            }
        }
    }
}

impl Side {
    // Remove manual assignments from both sides of the matching problem.
    pub fn assign(
        &self,
        team: &[Player],
        draft: &TeamDraft,
        guess: impl FnOnce(&[Player], &TeamDraft) -> Vec<Option<PickedBy>>,
    ) -> Vec<Option<PickedBy>> {
        if self.names.iter().all(String::is_empty) {
            return guess(team, draft);
        }
        let mut open = draft.clone();
        let mut free = team.to_vec();
        for (slot, name) in open.picks.iter_mut().zip(&self.names) {
            if !name.is_empty() && slot.take().is_some() && name != "-" {
                free.retain(|p| !p.name.eq_ignore_ascii_case(name));
            }
        }
        let mut answer = guess(&free, &open);
        for ((slot, name), pick) in answer.iter_mut().zip(&self.names).zip(&draft.picks) {
            if !name.is_empty() && name != "-" && pick.is_some() {
                *slot = Some(PickedBy {
                    name: name.clone(),
                    record: None,
                });
            }
        }
        answer
    }
}

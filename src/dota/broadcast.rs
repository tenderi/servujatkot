//! Broadcast state. Keep presentation choices separate from GSI and recordings.
use super::{
    gsi::Side,
    heroes,
    overlay::{MatchInfo, TeamInfo},
    players::{HeroStats, Player},
};
use maud::{Markup, html};
use serde::Deserialize;
use std::time::Instant;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize, clap::ValueEnum)]
#[serde(rename_all = "lowercase")]
pub enum Lang {
    #[default]
    En,
    Fi,
}
impl Lang {
    pub fn t<'a>(self, en: &'a str, fi: &'a str) -> &'a str {
        if self == Self::Fi { fi } else { en }
    }
    pub fn code(self) -> &'static str {
        self.t("en", "fi")
    }
    pub fn games(self, n: u32) -> String {
        let word = if n == 1 {
            self.t("game", "peli")
        } else {
            self.t("games", "peliä")
        };
        format!("{n} {word}")
    }
    pub fn series(self, n: i64) -> String {
        if self == Self::En {
            return format!("Best of {n}");
        }
        match n {
            1 => "Yksi peli".into(),
            3 => "Paras kolmesta".into(),
            5 => "Paras viidestä".into(),
            7 => "Paras seitsemästä".into(),
            _ => format!("{} voittoon", n / 2 + 1),
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize, clap::ValueEnum)]
#[serde(rename_all = "kebab-case")]
pub enum Theme {
    #[default]
    Classic,
    #[serde(alias = "nordic")]
    #[value(alias = "nordic")]
    NordicBeer,
}
impl Theme {
    pub fn code(self) -> &'static str {
        match self {
            Self::Classic => "classic",
            Self::NordicBeer => "nordic-beer",
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Scene {
    /// Clear the program source to reveal the game capture below.
    Game,
    Bar,
    Full,
    Intro,
    Spotlight,
    Scoreboard,
    #[default]
    Starting,
    Break,
    Victory,
}
impl Scene {
    pub const SOURCES: [Scene; 8] = [
        Self::Starting,
        Self::Intro,
        Self::Full,
        Self::Bar,
        Self::Scoreboard,
        Self::Spotlight,
        Self::Break,
        Self::Victory,
    ];
    pub fn code(self) -> &'static str {
        match self {
            Self::Game => "game",
            Self::Bar => "bar",
            Self::Full => "full",
            Self::Intro => "intro",
            Self::Spotlight => "spotlight",
            Self::Scoreboard => "scoreboard",
            Self::Starting => "starting",
            Self::Break => "break",
            Self::Victory => "victory",
        }
    }
    pub fn path(self) -> &'static str {
        match self {
            Self::Bar => "draft",
            Self::Full => "draft/full",
            _ => self.code(),
        }
    }
    pub fn label(self, l: Lang) -> &'static str {
        match self {
            Self::Game => l.t("Game only", "Pelkkä peli"),
            Self::Bar => l.t("Draft bar", "Valintapalkki"),
            Self::Full => l.t("Full draft", "Valinnat"),
            Self::Intro => l.t("Match intro", "Otteluesittely"),
            Self::Spotlight => l.t("Player spotlight", "Pelaajaesittely"),
            Self::Scoreboard => l.t("Series score", "Sarjatilanne"),
            Self::Starting => l.t("Starting soon", "Alkaa pian"),
            Self::Break => l.t("Intermission", "Tauko"),
            Self::Victory => l.t("Victory", "Voitto"),
        }
    }
}

#[derive(Default, Clone, Copy, Deserialize)]
pub struct Style {
    pub theme: Theme,
    pub lang: Lang,
}

#[derive(Default, Clone, Copy, Deserialize, PartialEq)]
#[serde(rename_all = "lowercase")]
pub enum Winner {
    #[default]
    Auto,
    Radiant,
    Dire,
}

fn number<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Option<u8>, D::Error> {
    let s = String::deserialize(d)?;
    if s.is_empty() {
        Ok(None)
    } else {
        s.parse().map(Some).map_err(serde::de::Error::custom)
    }
}
#[derive(Default, Deserialize)]
#[serde(default)]
pub struct Series {
    pub event: String,
    #[serde(deserialize_with = "number", rename = "radiant_wins")]
    pub radiant: Option<u8>,
    #[serde(deserialize_with = "number", rename = "dire_wins")]
    pub dire: Option<u8>,
    #[serde(deserialize_with = "number")]
    pub best_of: Option<u8>,
    pub radiant_players: String,
    pub dire_players: String,
    pub winner: Winner,
}

#[derive(Default)]
pub struct Show {
    pub style: Style,
    pub scene: Scene,
    pub series: Series,
    pub player: usize,
    pub note: String,
    pub deadline: Option<Instant>,
}

impl Show {
    pub fn remaining(&self) -> Option<String> {
        self.deadline.map(|end| {
            let n = end
                .saturating_duration_since(Instant::now())
                .as_millis()
                .div_ceil(1000);
            format!("{:02}:{:02}", n / 60, n % 60)
        })
    }
}

#[derive(Default)]
pub struct Talent {
    pub name: String,
    pub hero: Option<&'static heroes::Hero>,
    pub history: Vec<(&'static heroes::Hero, super::players::Record)>,
}

impl Talent {
    fn from_player(p: &Player, stats: Option<&HeroStats>) -> Self {
        let mut history: Vec<_> = stats
            .into_iter()
            .flatten()
            .filter_map(|(id, r)| Some((heroes::by_id(*id)?, *r)))
            .collect();
        history.sort_by_key(|(h, r)| (std::cmp::Reverse(r.games), h.id));
        history.truncate(3);
        Self {
            name: p.name.clone(),
            hero: p.hero,
            history,
        }
    }
    pub fn lineup(
        names: &str,
        players: &[Player],
        lookup: impl Fn(u64) -> Option<std::sync::Arc<HeroStats>>,
    ) -> Vec<Self> {
        let player = |p: &Player| Self::from_player(p, lookup(p.account_id).as_deref());
        if names.trim().is_empty() {
            return players.iter().map(player).collect();
        }
        names
            .split(',')
            .map(str::trim)
            .filter(|n| !n.is_empty())
            .take(5)
            .map(|name| {
                players
                    .iter()
                    .find(|p| p.name.eq_ignore_ascii_case(name))
                    .map(player)
                    .unwrap_or_else(|| Self {
                        name: name.to_string(),
                        ..Self::default()
                    })
            })
            .collect()
    }
}

fn score(m: &MatchInfo, l: Lang) -> Markup {
    html! {
        div.scoreline {
            span {(m.radiant.name)} b {(m.radiant.wins)} i {"–"} b {(m.dire.wins)} span {(m.dire.name)}
        }
        @if let Some(n)=m.wins_needed {div.format {(l.series(2*n-1))}}
    }
}

fn lineup(team: &TeamInfo, side: &str, l: Lang) -> Markup {
    html! {
        section.lineup.(side) {
            h2 {(team.name)}
            @if team.players.is_empty() {p {(l.t("Awaiting lineup","Odotetaan kokoonpanoa"))}}
            @for (i,p) in team.players.iter().enumerate(){
                div {small {(format!("{:02}",i+1))} span {(p.name)}
                    @if let Some(h)=p.hero {img src=(h.portrait_url()) alt=(h.name);}
                }
            }
        }
    }
}

fn spotlight(show: &Show, m: &MatchInfo, l: Lang) -> Markup {
    let team = if show.player < 5 { &m.radiant } else { &m.dire };
    let Some(p) = team.players.get(show.player % 5) else {
        return html! {div.result {div.crest{} h1 {(l.t("Awaiting player","Odotetaan pelaajaa"))}}};
    };
    let art = p.hero.or_else(|| p.history.first().map(|(h, _)| *h));
    html! {
        div.player-sheet {
            div.bio {
                strong {(team.name)}
                h1 {(p.name)}
                @if let Some(hero)=p.hero {div.current {(l.t("Playing","Pelissä")) " · " (hero.name)}}
                @if !p.history.is_empty(){
                    h3 {(l.t("Most played","Pelatuimmat sankarit")) "  /  OpenDota"}
                    @for (h,r) in &p.history {
                        div.history {
                            img src=(h.portrait_url()) alt="";
                            b {(h.name)} span {(l.games(r.games))}
                            span { @if r.games>=5 {(100*u64::from(r.wins)/u64::from(r.games)) "%"} @else {"—"} }
                        }
                    }
                    small {(l.t("Games and win rate · public matches","Pelit ja voittoprosentti · julkiset ottelut"))}
                } @else {p {(l.t("No public stats available","Ei julkisia tilastoja"))}}
            }
            @if let Some(hero)=art {
                div.portrait {img src=(hero.render_image_url()) alt=(hero.name);}
            } @else {div.crest {}}
        }
    }
}

pub fn poster(scene: Scene, show: &Show, m: &MatchInfo, style: Style) -> Markup {
    let l = style.lang;
    let beer = style.theme == Theme::NordicBeer;
    let winner = match show.series.winner {
        Winner::Auto => m.winner,
        Winner::Radiant => Some(Side::Radiant),
        Winner::Dire => Some(Side::Dire),
    };
    html! {
        article.poster.(scene.code()){
            header.mast {
                b {"SERVUJATKOT"}
                span {(m.event.as_deref().unwrap_or(l.t("LAN party","Lanit")))}
                b {(scene.label(l))}
            }
            @match scene {
                Scene::Starting|Scene::Break=>{
                    @let start=scene==Scene::Starting;
                    div.pause {
                        div.crest {}
                        div {
                            div.ribbon {
                                @if beer { (l.t("On tap  /  Dota 2","Hanassa  /  Dota 2")) }
                                @else {"DOTA 2"}
                            }
                            h1 {
                                @if start {(l.t("Starting soon","Kohta alkaa"))}
                                @else if beer {(l.t("Beer break","Kaljatauko"))}
                                @else {(l.t("Intermission","Tauko"))}
                            }
                            p {
                                @if !show.note.is_empty(){(show.note)}
                                @else if beer && start {(l.t("Five players. Six beers. Who gets the last one?","Viisi pelaajaa. Kuusi kaljaa. Kuka saa viimeisen?"))}
                                @else if beer {(l.t("Courier on its way. Five lagers and a ward.","Kuriiri on matkalla. Viisi kaljaa ja yksi ward."))}
                                @else {(l.t("Stay tuned","Pysy kanavalla"))}
                            }
                            @if let Some(time)=show.remaining() {div.countdown {(time)}}
                        }
                    }
                }
                Scene::Intro=>{
                    div.versus-board{
                        (lineup(&m.radiant,"left",l))
                        div.duel {div.crest {} b {"VS"} @if let Some(n)=m.wins_needed {span {(l.series(2*n-1))}}}
                        (lineup(&m.dire,"right",l))
                    }
                }
                Scene::Scoreboard=>{
                    div.scoreboard-inner{div.crest {} (score(m,l))}
                }
                Scene::Spotlight=>{(spotlight(show,m,l))}
                Scene::Victory=>{
                    div.result {
                        div.crest {}
                        @if let Some(side)=winner {
                            @if beer {div.foam aria-hidden="true" {
                                @for i in 0..28 {i style=(format!("--x:{}%;--size:{}px;--delay:-{}ms",if i%2==0{3+(i*7)%21+i/2}else{96-(i*11)%23-i/2},10+(i*17)%32,(i*787)%4300)) {}}
                            }}
                            div.ribbon { @if beer {(l.t("Raise a glass to","Malja voittajille"))} @else {(l.t("Winners","Voittajat"))} }
                            h1 {(m.team(side).name)}
                            (score(m,l))
                        } @else {h1 {(l.t("Result pending","Tulos avoinna"))}}
                    }
                }
                _=>{}
            }
        }
    }
}

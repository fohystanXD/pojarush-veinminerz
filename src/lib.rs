//! Vein Miner: breaking a log with an axe brings the whole tree down, and an ore with a pickaxe takes its
//! vein. Every block breaks as if by hand: its drops, its experience and the tool's wear.
use mod_api::{
    BreakBlockEvent, Command, CommandSource, ConfigPath, Flow, GameMode, Host, Hooks, LevelRef,
    PlayerRef, RegisterCommandsEvent, RunModCommandEvent, ServerHost, Text,
};
use std::{
    collections::{HashSet, VecDeque},
    sync::atomic::{AtomicBool, Ordering},
};

/// How many more blocks one break takes, and how many it looks at to find them.
const MORE: usize = 63;
const SEARCHED: usize = 512;
/// A tree is bigger than a vein: a whole tree, however tall, is up to this many more logs, found
/// among this many blocks looked at.
const MORE_LOGS: usize = 512;
const SEARCHED_LOGS: usize = 20_000;

#[derive(Default)]
pub struct VeinMiner {
    /// The blocks of a vein are being broken: their own breaks start nothing.
    breaking: AtomicBool,
}

/// What a block is part of, and the tool it takes: the wood of a tree or the ore of a vein, by
/// name, whatever its shape or the stone around it.
fn family(id: &str) -> Option<(&'static str, String)> {
    let name = id.rsplit(':').next().unwrap_or(id);
    for wood in ["_log", "_stem", "_wood", "_hyphae"] {
        if let Some(tree) = name.strip_suffix(wood) {
            return Some(("_axe", tree.trim_start_matches("stripped_").to_owned()));
        }
    }
    if name.ends_with("_ore") || name == "ancient_debris" {
        // Quartz is the Nether's alone; its gold is gold.
        let ore = name.trim_start_matches("deepslate_").trim_start_matches("nether_");
        return Some(("_pickaxe", ore.to_owned()));
    }
    None
}

/// The leaves (or the nether's caps) a tree has on it. A pile of logs or a log house has none.
fn canopy(id: &str) -> bool {
    let name = id.rsplit(':').next().unwrap_or(id);
    name.ends_with("_leaves") || name.ends_with("_wart_block")
}

/// The blocks of the same tree or vein as `start`, nearest first. A tree is all its logs and only
/// counts as a tree if it has leaves: the logs of a house stay.
fn vein(host: &dyn Host, level: LevelRef, start: [i32; 3], family_of: &str, tree: bool) -> Vec<[i32; 3]> {
    let (more, searched) = if tree { (MORE_LOGS, SEARCHED_LOGS) } else { (MORE, SEARCHED) };
    let mut seen = HashSet::from([start]);
    let mut queue = VecDeque::from([start]);
    let mut found = Vec::new();
    let mut leaves = false;
    'search: while let Some([x, y, z]) = queue.pop_front() {
        for i in 0..27 {
            let at = [x + i % 3 - 1, y + i / 3 % 3 - 1, z + i / 9 - 1];
            if !seen.insert(at) {
                continue;
            }
            if seen.len() > searched || found.len() >= more {
                break 'search;
            }
            let id = level.block(host, at).map(|block| block.id(host));
            leaves |= tree && id.as_deref().is_some_and(canopy);
            if id.and_then(|id| family(&id)).is_some_and(|(_, other)| other == family_of) {
                found.push(at);
                queue.push_back(at);
            }
        }
    }
    if tree && !leaves { Vec::new() } else { found }
}

/// The file that says a player turned it off for themselves, in this world.
fn off_file(player: PlayerRef) -> Option<ConfigPath> {
    ConfigPath::new(&format!("off/{:032x}", player.uuid())).ok()
}
fn is_off(host: &dyn ServerHost, player: PlayerRef) -> bool {
    off_file(player).is_some_and(|file| host.world_data_files().read(&file).is_ok())
}

/// The kind of tool in the player's hand (`minecraft:iron_axe`).
fn held(host: &dyn ServerHost, player: PlayerRef) -> Option<String> {
    let slot = player.selected_slot(host)?;
    let slots = player.inventory_slots(host)?;
    let (_, stack) = slots.iter().find(|(at, _)| *at as usize == slot)?;
    Some(stack.item().id(host))
}

#[mod_api::horizon_mod]
impl Hooks for VeinMiner {
    fn break_block(&self, host: &mut dyn ServerHost, event: &mut BreakBlockEvent<'_>) -> Flow {
        if self.breaking.load(Ordering::Relaxed) {
            return Flow::Continue;
        }
        let Some(player) = host.acting_player() else { return Flow::Continue };
        let mode = player.game_mode(host);
        if !matches!(mode, Some(GameMode::Survival | GameMode::Adventure)) || is_off(host, player) {
            return Flow::Continue;
        }
        let Some(level) = player.level(host) else { return Flow::Continue };
        let block = level.block(host, event.pos).map(|block| block.id(host));
        let Some((tool, name)) = block.and_then(|id| family(&id)) else {
            return Flow::Continue;
        };
        let has_tool = |host: &dyn ServerHost| held(host, player).is_some_and(|id| id.ends_with(tool));
        if !has_tool(host) {
            return Flow::Continue;
        }
        self.breaking.store(true, Ordering::Relaxed);
        for at in vein(&*host, level, event.pos, &name, tool == "_axe") {
            // The tool may wear out on the way.
            if !has_tool(host) || !player.destroy_block(host, at, false) {
                break;
            }
        }
        self.breaking.store(false, Ordering::Relaxed);
        Flow::Continue
    }

    fn register_commands(&self, _: &mut dyn ServerHost, event: &mut RegisterCommandsEvent<'_>) {
        event.commands.push(Command::new("veinminer"));
    }

    fn run_mod_command(&self, host: &mut dyn ServerHost, event: &mut RunModCommandEvent<'_>) -> Flow {
        if event.command.literals.first().map(String::as_str) != Some("veinminer") {
            return Flow::Continue;
        }
        if let CommandSource::Player { player, .. } = event.source
            && let Some(file) = off_file(*player)
        {
            let off = !is_off(host, *player);
            let files = host.world_data_files();
            let kept = if off { files.write(&file, b"") } else { files.delete(&file) };
            let line = match kept {
                Ok(()) if off => "Vein Miner: off".to_owned(),
                Ok(()) => "Vein Miner: on".to_owned(),
                Err(e) => format!("Vein Miner: {e:?}"),
            };
            let _ = player.tell(host, Text::literal(line));
        }
        Flow::Cancel
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_block_knows_its_tree_or_vein() {
        let of = |id: &str| family(id).map(|(tool, name)| format!("{name}{tool}"));
        assert_eq!(of("minecraft:oak_log").as_deref(), Some("oak_axe"));
        assert_eq!(of("minecraft:stripped_oak_wood"), of("minecraft:oak_log"));
        assert_eq!(of("minecraft:crimson_stem").as_deref(), Some("crimson_axe"));
        assert_eq!(of("minecraft:deepslate_iron_ore"), of("minecraft:iron_ore"));
        assert_eq!(of("minecraft:nether_gold_ore").as_deref(), Some("gold_ore_pickaxe"));
        assert_eq!(of("minecraft:stone"), None);
    }

    #[test]
    fn a_tree_has_leaves_a_house_does_not() {
        assert!(canopy("minecraft:oak_leaves"));
        assert!(canopy("minecraft:warped_wart_block"));
        assert!(!canopy("minecraft:oak_planks"));
        assert!(!canopy("minecraft:oak_log"));
    }
}

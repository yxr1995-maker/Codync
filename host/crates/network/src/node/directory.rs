//! Who offers what: the last word from every other computer, and finding an agent by name.

use super::{Inner, locked};
use crate::mcp_proxy::{OfferedMcp, bound_offered_mcps};
use crate::roster::Role;
use crate::types::{Address, Peer};
use crate::wire::Agent;
use anyhow::{Result, anyhow, bail};
use iroh::EndpointId;

/// What a computer offered when it last answered, and whether the last try got through.
#[derive(Clone, PartialEq)]
pub(super) struct Seen {
    agents: Vec<Agent>,
    senders: Vec<String>,
    client: Option<String>,
    managers: Option<Vec<String>>,
    offered_mcps: Vec<OfferedMcp>,
    answered: bool,
}

/// Identity metadata exchanged in `Hello` requests and responses.
#[derive(Clone, Default)]
pub(super) struct SeenOffer {
    pub(super) agents: Vec<Agent>,
    pub(super) senders: Vec<String>,
    pub(super) client: Option<String>,
    pub(super) managers: Option<Vec<String>>,
    pub(super) offered_mcps: Vec<OfferedMcp>,
}

/// The computer name an address uses for this one before it is in a network.
const LOCAL: &str = "local";
/// What another computer's offer may hold before the rest is left out: these show in every app
/// and in agents' prompts.
const MAX_AGENTS: usize = 200;
const MAX_HANDLES: usize = 1024;
const MAX_AGENT_NAME: usize = 80;
const MAX_ABOUT: usize = 1024;

/// Another computer's agents within bounds: the first [`MAX_AGENTS`] with an id a letter can
/// carry ([`wire::MAX_ADDRESS`](crate::wire::MAX_ADDRESS)), their names and descriptions cut to length.
fn bounded(agents: Vec<Agent>) -> Vec<Agent> {
    let cut = |text: &mut String, max: usize| {
        if text.len() > max {
            let end = (0..=max).rev().find(|&i| text.is_char_boundary(i)).unwrap_or(0);
            text.truncate(end);
        }
    };
    agents
        .into_iter()
        .filter(|a| !a.id.is_empty() && a.id.len() <= crate::wire::MAX_ADDRESS)
        .take(MAX_AGENTS)
        .map(|mut a| {
            cut(&mut a.name, MAX_AGENT_NAME);
            cut(&mut a.about, MAX_ABOUT);
            a
        })
        .collect()
}

pub(super) fn valid_handle(handle: &str) -> Option<String> {
    let trimmed = handle.trim();
    if trimmed.is_empty() || trimmed.len() > crate::wire::MAX_ADDRESS || trimmed.contains(char::is_whitespace) {
        return None;
    }
    Some(trimmed.to_owned())
}

fn bounded_handles(handles: Vec<String>) -> Vec<String> {
    let mut out = Vec::new();
    for h in handles {
        if let Some(h) = valid_handle(&h)
            && !out.contains(&h)
        {
            out.push(h);
            if out.len() >= MAX_HANDLES {
                break;
            }
        }
    }
    out
}

impl Inner {
    /// Notes that `id` answered with `offer`, or (`None`) that it didn't.
    pub(super) fn saw(&self, id: EndpointId, offer: Option<SeenOffer>) {
        let mut seen = locked(&self.seen);
        let changed = if let Some(offer) = offer {
            let now = Seen {
                agents: bounded(offer.agents),
                senders: bounded_handles(offer.senders),
                client: offer.client.as_deref().and_then(valid_handle),
                managers: offer.managers.map(bounded_handles),
                offered_mcps: bound_offered_mcps(offer.offered_mcps),
                answered: true,
            };
            let before = seen.insert(id, now.clone());
            before.is_none_or(|b| {
                b.agents != now.agents || b.offered_mcps != now.offered_mcps || b.answered != now.answered
            })
        } else {
            locked(&self.sent_hello_gen).remove(&id);
            let heard = seen.entry(id).or_insert(Seen {
                agents: Vec::new(),
                senders: Vec::new(),
                client: None,
                managers: None,
                offered_mcps: Vec::new(),
                answered: false,
            });
            std::mem::replace(&mut heard.answered, false)
        };
        drop(seen);
        if changed {
            self.changed.send_replace(());
        }
    }

    pub(super) fn is_known_offline(&self, id: EndpointId) -> bool {
        locked(&self.seen).get(&id).is_some_and(|s| !s.answered) && self.open(id).is_none()
    }

    /// Verifies that `peer` legitimately owns `from_agent` for `caller`, returning `(owns, from_name, can_manage)`
    /// or an explicit refusal reason when rejected on capability grounds.
    pub(super) fn verify_manage_sender(
        &self,
        peer: EndpointId,
        peer_name: &str,
        caller: crate::wire::ManageCaller,
        from_agent: &str,
    ) -> std::result::Result<(bool, Option<String>, bool), String> {
        if peer == self.me() {
            let id = locked(&self.identity);
            return Ok(match caller {
                crate::wire::ManageCaller::Client => {
                    let owns = id.client_sender.as_deref().is_some_and(|c| c == from_agent);
                    (owns, None, false)
                }
                crate::wire::ManageCaller::Agent => {
                    if id.client_sender.as_deref().is_some_and(|c| c.eq_ignore_ascii_case(from_agent)) {
                        return Err(format!("{from_agent} is reserved for client requests"));
                    }
                    let agent = id.agents.iter().find(|(a, _)| a.id == from_agent).map(|(a, _)| a.name.clone());
                    let owns = agent.is_some() || id.senders.iter().any(|s| s == from_agent);
                    if !owns {
                        return Ok((false, None, false));
                    }
                    if let Some(managers) = &id.managers {
                        if !managers.iter().any(|m| m == from_agent) {
                            return Err(format!("{from_agent}@{peer_name} is not an authorized team manager"));
                        }
                        (true, agent, true)
                    } else {
                        (true, agent, false)
                    }
                }
            });
        }

        let seen = locked(&self.seen);
        let Some(s) = seen.get(&peer) else {
            return Ok((false, None, false));
        };
        match caller {
            crate::wire::ManageCaller::Client => {
                let owns = s.client.as_deref().is_some_and(|c| c == from_agent);
                Ok((owns, None, false))
            }
            crate::wire::ManageCaller::Agent => {
                if s.client.as_deref().is_some_and(|c| c.eq_ignore_ascii_case(from_agent)) {
                    return Err(format!("{from_agent} is reserved for client requests"));
                }
                let agent = s.agents.iter().find(|a| a.id == from_agent).map(|a| a.name.clone());
                let owns = agent.is_some() || s.senders.iter().any(|snd| snd == from_agent);
                if !owns {
                    return Ok((false, None, false));
                }
                if let Some(managers) = &s.managers {
                    if !managers.iter().any(|m| m == from_agent) {
                        return Err(format!("{from_agent}@{peer_name} is not an authorized team manager"));
                    }
                    Ok((true, agent, true))
                } else {
                    Ok((true, agent, false))
                }
            }
        }
    }

    /// This computer, then every other member as last heard, by name.
    pub(super) fn directory(&self) -> Vec<Peer> {
        let me = self.me();
        let roster = locked(&self.roster).clone();
        let mine = Peer {
            id: me,
            name: roster.as_ref().map_or_else(|| LOCAL.into(), |r| r.name(&me)),
            role: roster.as_ref().and_then(|r| r.role(&me)).unwrap_or(Role::Owner),
            me: true,
            online: true,
            agents: self.offered(),
        };
        let seen = locked(&self.seen);
        let mut others: Vec<Peer> = roster
            .iter()
            .flat_map(|r| r.members().iter())
            .filter(|(id, _)| **id != me)
            .map(|(id, m)| {
                let heard = seen.get(id);
                Peer {
                    id: *id,
                    name: m.name.clone(),
                    role: m.role,
                    me: false,
                    online: heard.is_some_and(|s| s.answered),
                    agents: heard.map(|s| s.agents.clone()).unwrap_or_default(),
                }
            })
            .collect();
        others.sort_by(|a, b| a.name.cmp(&b.name));
        std::iter::once(mine).chain(others).collect()
    }

    pub(super) fn resolve(&self, name: &str) -> Result<Address> {
        let name = name.trim();
        let peers = self.directory();
        if name.contains('@') {
            let address: Address = name.parse()?;
            let peer = peers
                .iter()
                .find(|p| p.name.eq_ignore_ascii_case(&address.computer))
                .ok_or_else(|| anyhow!("no computer called {}", address.computer))?;
            return Ok(Address { agent: address.agent, computer: peer.name.clone() });
        }
        // Nearest first: this computer's own agents win.
        let found: Vec<Address> = peers
            .iter()
            .filter(|p| p.agents.iter().any(|a| a.id == name))
            .map(|p| Address { agent: name.into(), computer: p.name.clone() })
            .collect();
        match &found[..] {
            [] => bail!("no agent called {name}; list the agents to see who is around"),
            [only] => Ok(only.clone()),
            [first, ..] if peers[0].agents.iter().any(|a| a.id == name) => Ok(first.clone()),
            many => {
                let names: Vec<String> = many.iter().map(ToString::to_string).collect();
                bail!("more than one agent is called {name}: {}; use the full address", names.join(", "))
            }
        }
    }

    pub(super) fn offers_agent(&self, peer: &EndpointId, agent: &str) -> bool {
        if *peer == self.me() {
            return self.offered().iter().any(|a| a.id == agent);
        }
        locked(&self.seen).get(peer).is_some_and(|s| s.agents.iter().any(|a| a.id == agent))
    }

    pub(super) fn owns_peer_agent(&self, peer: &EndpointId, agent: &str) -> bool {
        if *peer == self.me() {
            return self.owns_agent_sender(agent);
        }
        locked(&self.seen).get(peer).is_some_and(|s| {
            if s.client.as_deref().is_some_and(|c| c.eq_ignore_ascii_case(agent)) {
                return false;
            }
            s.agents.iter().any(|a| a.id == agent) || s.senders.iter().any(|snd| snd == agent)
        })
    }

    pub(super) fn peer_offered_mcps(&self) -> Vec<(EndpointId, String, Vec<OfferedMcp>)> {
        let me = self.me();
        let roster = locked(&self.roster).clone();
        let seen = locked(&self.seen);
        let mut out: Vec<(EndpointId, String, Vec<OfferedMcp>)> = roster
            .iter()
            .flat_map(|r| r.members().iter())
            .filter(|(id, _)| **id != me)
            .filter_map(|(id, m)| {
                let mcps = seen.get(id).map(|s| s.offered_mcps.clone()).unwrap_or_default();
                if mcps.is_empty() { None } else { Some((*id, m.name.clone(), mcps)) }
            })
            .collect();
        out.sort_by(|a, b| a.1.cmp(&b.1));
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::wire::AgentKind;

    #[test]
    fn another_computers_offer_is_cut_to_bounds() {
        let agent = |id: String, name: String, about: String| Agent { id, name, about, kind: AgentKind::Codync };
        let mut offer = vec![agent("x".repeat(257), "an id no letter carries".into(), String::new())];
        // Forty characters of any script is an address name a letter carries.
        offer.push(agent("審".repeat(40), "審計".into(), String::new()));
        offer.extend((0..300).map(|n| agent(format!("bot-{n}"), "é".repeat(100), "a".repeat(5000))));
        let kept = bounded(offer);
        assert_eq!(kept.len(), MAX_AGENTS);
        assert_eq!(kept[0].id, "審".repeat(40));
        assert_eq!(kept[1].id, "bot-0");
        assert!(kept[1].name.len() <= MAX_AGENT_NAME && kept[1].name.chars().all(|c| c == 'é'));
        assert_eq!(kept[1].about.len(), MAX_ABOUT);
    }
}

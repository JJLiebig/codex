//! Parses complete Herdr terminal deliveries. Sender labels are display attribution.

pub const CLIENT_VERSION_SUFFIX: &str = "+herdr-mail";
pub const CLIENT_ID_PREFIX: &str = "herdr-mail:";
pub const RECIPIENT: &str = "Herdr terminal";

pub fn in_herdr() -> bool {
    ["HC_TERMINAL_ID", "HC_TERMINAL_SOCKET"]
        .iter()
        .all(|key| std::env::var_os(key).is_some_and(|value| !value.is_empty()))
}

#[derive(Debug, PartialEq, Eq)]
pub struct Delivery<'a> {
    pub sender: &'a str,
    pub reach: Option<&'a str>,
    pub body: &'a str,
    pub envelope: &'a str,
}

pub fn parse(input: &str) -> Option<Vec<Delivery<'_>>> {
    let mut rest = input.trim();
    let mut deliveries = Vec::new();
    while !rest.is_empty() {
        let (sender, reach, body) = if let Some(body) = rest.strip_prefix("<hc>") {
            ("Herdr", None, body)
        } else {
            let (sender, suffix) = rest.strip_prefix("<hc from=\"")?.split_once('"')?;
            let address = sender
                .split_once(' ')
                .map_or(sender, |(address, _)| address);
            let terminal = address
                .rsplit_once('/')
                .map_or(address, |(_, terminal)| terminal);
            let number = terminal.strip_prefix('t')?;
            // Herdr terminal IDs use base 30 after the initial nonzero digit.
            if !number.starts_with(|c| matches!(c, '1'..='9'))
                || !number
                    .bytes()
                    .all(|byte| b"0123456789bcdfghjkmnpqrstvwxyz".contains(&byte))
                || sender.contains(['<', '>'])
                || sender.chars().any(char::is_control)
            {
                return None;
            }
            if let Some(body) = suffix.strip_prefix('>') {
                (sender, None, body)
            } else {
                let (reach, body) = suffix.strip_prefix(" reach=\"")?.split_once("\">")?;
                if !reach
                    .strip_prefix("hc send ")?
                    .strip_suffix(" when done or stuck")
                    .is_some_and(|destination| destination == address)
                {
                    return None;
                }
                (sender, Some(reach), body)
            }
        };
        let (body, remaining) = body.split_once("</hc>")?;
        if body.contains("<hc>") || body.contains("<hc ") {
            return None;
        }
        deliveries.push(Delivery {
            sender,
            reach,
            body,
            envelope: &rest[..rest.len() - remaining.len()],
        });
        rest = remaining.trim_start();
    }
    (!deliveries.is_empty()).then_some(deliveries)
}

#[cfg(test)]
#[path = "herdr_mail_tests.rs"]
mod tests;

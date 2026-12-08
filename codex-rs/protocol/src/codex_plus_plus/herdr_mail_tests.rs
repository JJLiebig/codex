use super::*;
use pretty_assertions::assert_eq;

#[test]
fn distinguishes_full_deliveries_from_mixed_or_ambiguous_envelopes() {
    let report =
        r#"<hc from="t1b lead" reach="hc send t1b when done or stuck">Review completed</hc>"#;
    let notice = "<hc>t4 exited (exit 3). Read: hc read t4</hc>";
    assert_eq!(
        parse(&format!("{report}\n{notice}")),
        Some(vec![
            Delivery {
                sender: "t1b lead",
                reach: Some("hc send t1b when done or stuck"),
                body: "Review completed",
                envelope: report,
            },
            Delivery {
                sender: "Herdr",
                reach: None,
                body: "t4 exited (exit 3). Read: hc read t4",
                envelope: notice,
            },
        ]),
    );
    for input in [
        format!("Here is a quote:\n{report}"),
        format!("{report}\nMy instruction"),
        format!("{report}\nHuman text\n{notice}"),
        format!("<hc>{report}</hc>"),
        format!("{report}</hc>"),
    ] {
        assert_eq!(parse(&input), None, "{input}");
    }
}

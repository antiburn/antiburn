const SKILL: &str = include_str!("../skills/antiburn/SKILL.md");

#[test]
fn skill_distinguishes_local_truncation_from_cloud_paging() {
    let text = SKILL.split_whitespace().collect::<Vec<_>>().join(" ");
    for rule in [
        "Local search has no cursor",
        "`page.truncated` is `true`",
        "Narrow the query or raise `--limit` to 100",
        "at most 100 results per page",
        "until `page.next_cursor` is `null`",
        "stop early or miss a page, report a partial count",
    ] {
        assert!(text.contains(rule), "missing search guidance: {rule}");
    }
}

#[cfg(feature = "cloud")]
#[test]
fn skill_continues_the_same_filtered_cloud_search() {
    use antiburn_cli::cli::Cli;
    use clap::Parser;

    let mut examples = SKILL
        .lines()
        .filter(|line| line.starts_with("antiburn search ") && line.contains("--pr "));
    let first = examples.next().unwrap();
    let second = examples.next().unwrap();
    assert!(first.contains("--source cloud --workspace '<workspace_id>'"));
    assert!(first.contains("--limit 100 --json"));
    assert_eq!(second, format!("{first} --after '<next_cursor>'"));

    for example in [first, second] {
        let command = example
            .replace("<workspace_id>", "18bb7532-8c59-45bc-b4b7-fc11ad27c5c1")
            .replace("<next_cursor>", "synthetic-next");
        Cli::try_parse_from(shlex::split(&command).unwrap()).unwrap();
    }
}

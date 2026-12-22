const SKILL: &str = include_str!("../skills/antiburn/SKILL.md");

#[test]
fn skill_distinguishes_local_truncation_from_cloud_paging() {
    let text = SKILL.replace("\r\n", "\n");
    let mut sections = text
        .split("\n## ")
        .filter_map(|s| s.strip_prefix("Paging\n"));
    let paging = sections.next().expect("missing Paging section");
    assert!(sections.next().is_none(), "duplicate Paging section");
    let (local, cloud) = paging.split_once("**Cloud search**").unwrap();
    for token in [
        "**Local search**",
        "page.truncated",
        "--limit",
        "100",
        "partial",
    ] {
        assert!(local.contains(token), "missing local rule: {token}");
    }
    assert!(!local.contains("--after"));
    for token in [
        "page.next_cursor",
        "--after",
        "null",
        "100",
        "repeat",
        "partial",
    ] {
        assert!(cloud.contains(token), "missing Cloud rule: {token}");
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

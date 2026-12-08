//! Negative security tests for Typst escaping (Gap 0018).

use tantra_agent_report::{Metric, ReportSection, ResearchNote, TearsheetReport, typst_escape};

fn strip_escaped_hashes(s: &str) -> String {
    s.replace("\\#", "")
}

#[test]
fn typst_escape_neutralizes_read_image_and_include_directives() {
    let payload = "#read(\"/etc/passwd\") #image(\"/tmp/x.png\") #include \"secret.typ\"";
    let escaped = typst_escape(payload);
    assert!(escaped.contains("\\#read("));
    assert!(escaped.contains("\\#image("));
    assert!(escaped.contains("\\#include"));
    assert!(!strip_escaped_hashes(&escaped).contains("#read("));
    assert!(!strip_escaped_hashes(&escaped).contains("#image("));
    assert!(!strip_escaped_hashes(&escaped).contains("#include"));
}

#[test]
fn tearsheet_and_note_escape_all_untrusted_fields() {
    let poison_title = "Alpha ] #read(\"/etc/passwd\") [";
    let poison_body = "Body #include \"/etc/shadow\" <lbl> $x$ *bold*";

    let mut report = TearsheetReport::new(poison_title);
    report.add_metric(Metric::new("M[1]", "#read(\"/etc/passwd\")"));
    report.add_section(ReportSection::new("Sec #eval", poison_body));
    let t_out = report.to_typst();
    assert!(t_out.contains("\\#read("));
    assert!(t_out.contains("\\#include"));
    assert!(!strip_escaped_hashes(&t_out).contains("#read("));
    assert!(!strip_escaped_hashes(&t_out).contains("#include"));
    assert!(!strip_escaped_hashes(&t_out).contains("#eval"));

    let mut note = ResearchNote::new(poison_title, "#read(\"/etc/passwd\")", poison_body)
        .add_evidence("#read(\"/etc/hosts\")");
    note.entry_rule = "#image(\"exfil.png\")".into();
    note.exit_rule = "#include \"pwn.typ\"".into();
    note.add_metric(Metric::new("Sharpe", "#read(\"/etc/shadow\")"));
    note.add_section(ReportSection::new("Sec", poison_body));

    let n_out = note.to_typst();
    assert!(n_out.contains("\\#read("));
    assert!(n_out.contains("\\#image("));
    assert!(n_out.contains("\\#include"));
    assert!(!strip_escaped_hashes(&n_out).contains("#read("));
    assert!(!strip_escaped_hashes(&n_out).contains("#image("));
    assert!(!strip_escaped_hashes(&n_out).contains("#include"));
}

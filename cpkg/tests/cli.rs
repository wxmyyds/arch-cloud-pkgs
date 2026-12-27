//! Exercise the binary's streams and exit codes without a registry or pacman.
use std::process::{Command, Output};

fn run(locale: &str, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_cpkg"))
        .env("LC_ALL", locale)
        .args(args)
        .output()
        .unwrap()
}

fn diagnostic(locale: &str, args: &[&str], expected: &str) {
    let output = run(locale, args);
    assert_eq!(output.status.code(), Some(1));
    assert!(output.stdout.is_empty());
    assert_eq!(String::from_utf8(output.stderr).unwrap(), expected);
}

#[test]
fn translated_errors_use_pacman_spacing_and_color_boundaries() {
    diagnostic("C", &[], "error: no operation specified (use -h for help)\n");
    diagnostic("zh_CN.UTF-8", &[], "错误：没有指定操作 (使用 -h 获取帮助) \n");
    diagnostic("C", &["--color=always", "-Sil"],
        "\x1b[1;31merror: \x1b[0minvalid option: '--info' and '--list' may not be used together\n");
    diagnostic("zh_CN.UTF-8", &["-Si", "--list", "--color=always"],
        "\x1b[1;31m错误：\x1b[0m无效选项： 选项 '--info' 和 '--list' 不可以同时使用\n");
    diagnostic("C", &["--color=always", "--color=never", "-S"],
        "error: no targets specified (use -h for help)\n");
    diagnostic("C", &["--color=auto", "-S"], "error: no targets specified (use -h for help)\n");
}

#[test]
fn invalid_search_and_unknown_repositories_fail_before_fetching_the_catalog() {
    diagnostic("C", &["-Ss", "["], "error: search failed: invalid regular expression\n");
    diagnostic("zh_CN.UTF-8", &["-Ss", "["], "错误：search failed: 无效的正则表达式\n");
    diagnostic("C", &["-Sl", "bad", "bad"],
        "error: repository \"bad\" was not found.\nerror: repository \"bad\" was not found.\n");
}

#[test]
fn option_diagnostics_have_only_the_program_prefix() {
    diagnostic("C", &["-b"], "cpkg: option requires an argument -- 'b'\n");
    diagnostic("C", &["--color=always", "-Z"], "cpkg: invalid option -- 'Z'\n");
    diagnostic("zh_CN.UTF-8", &["--list=x"], "cpkg: 选项 \"--list\" 不允许有参数\n");
}

#[test]
fn help_and_version_are_offline_and_do_not_emit_cursor_controls_to_pipes() {
    for args in [vec!["-h", "--color=bad"], vec!["-V"], vec!["--version"]] {
        let output = run("C", &args);
        assert!(output.status.success());
        assert!(output.stderr.is_empty());
        assert!(output.stdout.starts_with(b"cpkg "));
        assert!(!output.stdout.contains(&0x1b));
    }
}

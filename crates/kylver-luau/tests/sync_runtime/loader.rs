// SPDX-License-Identifier: MIT

use super::*;

pub(super) fn symlinks(tmp: &TempDir) {
    let outside_secret = tmp.path().join("secret.txt");
    fs::write(&outside_secret, "top-secret").expect("write secret");

    // 1. [BUG-3] Symlinked entry script rejected.
    let sym_script_dir = tmp.path().join("sym_script");
    fs::create_dir_all(&sym_script_dir).expect("mkdir");
    fs::write(
        sym_script_dir.join("manifest.toml"),
        "id = \"test.sym1\"\nname = \"Sym1\"\nkind = \"sync\"\n",
    )
    .expect("write manifest");
    std::os::unix::fs::symlink(&outside_secret, sym_script_dir.join("sync.luau"))
        .expect("create symlink");
    assert!(matches!(
        SyncPlugin::load_from_dir(&sym_script_dir, ManifestSource::User),
        Err(LuauError::InvalidManifest { .. })
    ));

    // 2. [BUG-3] Symlinked template file rejected.
    let sym_tmpl_dir = tmp.path().join("sym_tmpl");
    fs::create_dir_all(sym_tmpl_dir.join("templates")).expect("mkdir");
    fs::write(
        sym_tmpl_dir.join("manifest.toml"),
        "id = \"test.sym2\"\nname = \"Sym2\"\nkind = \"sync\"\ntemplates = [\"templates/a.tmpl\"]\n",
    )
    .expect("write manifest");
    fs::write(
        sym_tmpl_dir.join("sync.luau"),
        "return { reduce = function() return { ops = {} } end }",
    )
    .expect("write script");
    std::os::unix::fs::symlink(&outside_secret, sym_tmpl_dir.join("templates/a.tmpl"))
        .expect("create symlink");
    assert!(matches!(
        SyncPlugin::load_from_dir(&sym_tmpl_dir, ManifestSource::User),
        Err(LuauError::InvalidManifest { .. })
    ));

    // 3. [BUG-3] Symlinked intermediate `templates/` directory escaping plugin dir rejected.
    let outside_dir = tmp.path().join("outside_templates");
    fs::create_dir_all(&outside_dir).expect("mkdir outside");
    fs::write(outside_dir.join("a.tmpl"), "leaked").expect("write outside tmpl");
    let sym_parent_dir = tmp.path().join("sym_parent");
    fs::create_dir_all(&sym_parent_dir).expect("mkdir");
    fs::write(
        sym_parent_dir.join("manifest.toml"),
        "id = \"test.sym3\"\nname = \"Sym3\"\nkind = \"sync\"\ntemplates = [\"templates/a.tmpl\"]\n",
    )
    .expect("write manifest");
    fs::write(
        sym_parent_dir.join("sync.luau"),
        "return { reduce = function() return { ops = {} } end }",
    )
    .expect("write script");
    std::os::unix::fs::symlink(&outside_dir, sym_parent_dir.join("templates"))
        .expect("create dir symlink");
    assert!(matches!(
        SyncPlugin::load_from_dir(&sym_parent_dir, ManifestSource::User),
        Err(LuauError::InvalidManifest { .. })
    ));
}

pub(super) fn oversized_files(tmp: &TempDir) {
    // 4. [BUG-3] Oversized script (> MAX_SCRIPT_BYTES) rejected.
    let big_script_dir = tmp.path().join("big_script");
    write_plugin(
        &big_script_dir,
        "id = \"test.bigscript\"\nname = \"BigScript\"\nkind = \"sync\"\n",
        &format!("-- {}", "a".repeat(MAX_SCRIPT_BYTES + 1)),
    );
    assert!(matches!(
        SyncPlugin::load_from_dir(&big_script_dir, ManifestSource::User),
        Err(LuauError::InvalidManifest { .. })
    ));

    // 5. Oversized template (> MAX_TEMPLATE_BYTES) rejected.
    let big_dir = tmp.path().join("big");
    fs::create_dir_all(big_dir.join("templates")).expect("mkdir");
    fs::write(
        big_dir.join("manifest.toml"),
        r#"
id = "test.big"
name = "Big"
kind = "sync"
templates = ["templates/huge.tmpl"]
"#,
    )
    .expect("write manifest");
    fs::write(
        big_dir.join("sync.luau"),
        "return { reduce = function() return { ops = {} } end }",
    )
    .expect("write script");
    fs::write(
        big_dir.join("templates/huge.tmpl"),
        "a".repeat(MAX_TEMPLATE_BYTES + 1),
    )
    .expect("write huge template");
    assert!(matches!(
        SyncPlugin::load_from_dir(&big_dir, ManifestSource::User),
        Err(LuauError::InvalidManifest { .. })
    ));
}

pub(super) fn template_count(tmp: &TempDir) {
    // 6. Too many templates (> MAX_TEMPLATES_PER_PLUGIN) rejected.
    let many_dir = tmp.path().join("many");
    fs::create_dir_all(many_dir.join("templates")).expect("mkdir");
    let names: Vec<String> = (0..=MAX_TEMPLATES_PER_PLUGIN)
        .map(|i| format!("\"templates/t{i}.tmpl\""))
        .collect();
    fs::write(
        many_dir.join("manifest.toml"),
        format!(
            "id = \"test.many\"\nname = \"Many\"\nkind = \"sync\"\ntemplates = [{}]\n",
            names.join(", ")
        ),
    )
    .expect("write manifest");
    fs::write(
        many_dir.join("sync.luau"),
        "return { reduce = function() return { ops = {} } end }",
    )
    .expect("write script");
    assert!(matches!(
        SyncPlugin::load_from_dir(&many_dir, ManifestSource::User),
        Err(LuauError::InvalidManifest { .. })
    ));
}

pub(super) fn write_system_plugins(sys_dir: &Path) {
    let sys_a = sys_dir.join("kylver.alpha");
    write_plugin(
        &sys_a,
        r#"
id = "kylver.alpha"
name = "Bundled Alpha"
kind = "sync"
[permissions]
writes = ["$XDG_CONFIG_HOME/alpha/theme.conf"]
"#,
        r#"
return {
    reduce = function(_ctx)
        return { ops = { { kind = "write", path = "$XDG_CONFIG_HOME/alpha/theme.conf", content = "bundled" } } }
    end
}
"#,
    );

    let sys_b = sys_dir.join("kylver.beta");
    write_plugin(
        &sys_b,
        r#"
id = "kylver.beta"
name = "Bundled Beta"
kind = "sync"
"#,
        "return { reduce = function() return { ops = {} } end }",
    );
}

pub(super) fn write_user_plugins(user_dir: &Path) -> PathBuf {
    let user_a = user_dir.join("alpha-override");
    write_plugin(
        &user_a,
        r#"
id = "kylver.alpha"
name = "User Alpha"
kind = "sync"
[permissions]
writes = ["$XDG_CONFIG_HOME/alpha/theme.conf"]
"#,
        r#"
return {
    reduce = function(_ctx)
        return { ops = { { kind = "write", path = "$XDG_CONFIG_HOME/alpha/theme.conf", content = "user-override" } } }
    end
}
"#,
    );

    let user_broken = user_dir.join("broken");
    fs::create_dir_all(&user_broken).expect("mkdir broken");
    fs::write(
        user_broken.join("manifest.toml"),
        r#"
id = "kylver.broken"
name = "Broken"
kind = "sync"
[permissions]
writes = ["$HOME/.ssh/authorized_keys"]
"#,
    )
    .expect("write broken manifest");

    user_broken
}

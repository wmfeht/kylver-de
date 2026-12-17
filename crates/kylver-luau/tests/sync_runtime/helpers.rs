// SPDX-License-Identifier: MIT

use super::*;

pub(super) fn assert_colors(lua: &Lua) {
    // Verify all kylver.color functions including [EDGE-CASE-3] f64 clamping before f32 cast.
    let color_ok: bool = lua
        .load(
            r##"
local c = kylver.color
assert(c.strip_hash("#5e9cff") == "5e9cff")
assert(c.strip_hash("5e9cff") == "5e9cff")

local rgb = c.rgb("#5e9cff")
assert(rgb.r == 94 and rgb.g == 156 and rgb.b == 255)

local rgbf = c.rgb_f("#ffffff")
assert(math.abs(rgbf.r - 1.0) < 1e-6 and math.abs(rgbf.g - 1.0) < 1e-6 and math.abs(rgbf.b - 1.0) < 1e-6)

assert(c.rgba_css("#5e9cff", 0.94) == "rgba(94, 156, 255, 0.94)")
assert(c.rgba_css("#5e9cff") == "rgba(94, 156, 255, 1)")
assert(c.argb_hex("#5e9cff", 0.94) == "#f05e9cff")
assert(c.argb_hex("#5e9cff") == "#ff5e9cff")
assert(c.argb_hex("#5e9cff", 1e300) == "#ff5e9cff")
assert(c.argb_hex("#5e9cff", -1e300) == "#005e9cff")
assert(c.with_alpha("#5e9cff", 0.5) == "#5e9cff80")
assert(c.with_alpha("#5e9cff", 1e300) == "#5e9cffff")
assert(c.with_alpha("#5e9cff", -1e300) == "#5e9cff00")
assert(c.blend("#000000", "#ffffff", 0.0) == "#000000")
assert(c.blend("#000000", "#ffffff", 1.0) == "#ffffff")
assert(c.blend("#000000", "#ffffff", 1e300) == "#ffffff")
assert(c.blend("#000000", "#ffffff", -1e300) == "#000000")

local lighter = c.lighten("#334455", 0.15)
local darker = c.darken("#334455", 0.15)
assert(c.luminance(lighter) > c.luminance("#334455"))
assert(c.luminance(darker) < c.luminance("#334455"))
assert(c.lighten("#334455", 1e300) == "#ffffff")
assert(c.darken("#334455", 1e300) == "#000000")

assert(math.abs(c.contrast_ratio("#000000", "#ffffff") - 21.0) < 1e-3)
assert(c.readable_on("#111318") == "#ffffff")
assert(c.readable_on("#f8fafc") == "#000000")
assert(c.readable_on("#111318", "#101010", "#eeeeee") == "#eeeeee")
return true
"##,
        )
        .eval()
        .expect("color helper assertions must pass");
    assert!(color_ok);

    // Helpers must be read-only.
    let mutate_err = lua
        .load("kylver.color.strip_hash = function() return '' end")
        .exec();
    assert!(mutate_err.is_err());
}

pub(super) fn assert_filters(lua: &Lua) {
    // Verify kylver.template.render including `argb_hex` alias.
    let rendered: String = lua
        .load(
            r##"
local vars = {
    name = "Tokyo Night",
    enabled = true,
    size = 12,
    surface = { base = "#5e9cff" },
    ansi = { [0] = "#15161e", red = "#f7768e" },
}
local tmpl = table.concat({
    "name={{ name | lower }}/{{ name | upper }}",
    "plain={{ surface.base | strip_hash }}",
    "chain={{ surface.base | strip_hash | upper }}",
    "csv={{ surface.base | rgb_csv }}",
    "css={{ surface.base | rgba_css(0.92) }}",
    "argb={{ surface.base | hex_argb }}",
    "argb_alias={{ surface.base | argb_hex(0.5) }}",
    "c0={{ ansi.0 }}",
    "red={{ ansi.red }}",
    "flag={{ enabled }}:{{ size }}",
    "braces={a={b}}",
}, "\n")
return kylver.template.render(tmpl, vars)
"##,
        )
        .eval()
        .expect("template render must succeed");

    assert_eq!(
        rendered,
        [
            "name=tokyo night/TOKYO NIGHT",
            "plain=5e9cff",
            "chain=5E9CFF",
            "csv=94, 156, 255",
            "css=rgba(94, 156, 255, 0.92)",
            "argb=#ff5e9cff",
            "argb_alias=#805e9cff",
            "c0=#15161e",
            "red=#f7768e",
            "flag=true:12",
            "braces={a={b}}",
        ]
        .join("\n")
    );
}

pub(super) fn assert_template_errors(lua: &Lua) {
    // Template error cases including empty parens on no-arg filters and [BLOCKER-3] DoS bounds.
    let too_many_filters = format!(
        "kylver.template.render(\"{{{{ a {} }}}}\", {{ a = \"x\" }})",
        "| lower ".repeat(MAX_TEMPLATE_FILTERS + 1)
    );
    let too_many_segments = format!(
        "kylver.template.render(\"{{{{ {} }}}}\", {{ a = {{}} }})",
        vec!["a"; MAX_TEMPLATE_PATH_SEGMENTS + 1].join(".")
    );
    let too_many_placeholders = format!(
        "kylver.template.render(string.rep(\"{{{{a}}}}\", {}), {{ a = \"x\" }})",
        MAX_TEMPLATE_PLACEHOLDERS + 1
    );
    let output_bomb =
        r#"kylver.template.render(string.rep("{{big}}", 200), { big = string.rep("A", 10000) })"#;
    let huge_template = format!(
        "kylver.template.render(string.rep(\"x\", {}), {{}})",
        MAX_TEMPLATE_BYTES + 1
    );

    let bad_templates = [
        r##"kylver.template.render("hello {{ missing.key }}", { a = 1 })"##,
        r##"kylver.template.render("{{ bg | nope }}", { bg = "#112233" })"##,
        r##"kylver.template.render("{{ bg | rgba_css(abc) }}", { bg = "#112233" })"##,
        r##"kylver.template.render("{{ bg | strip_hash() }}", { bg = "#112233" })"##,
        r##"kylver.template.render("{{ bg | lower() }}", { bg = "#112233" })"##,
        r##"kylver.template.render("unclosed {{ bg", { bg = "#112233" })"##,
        r##"kylver.template.render("nested {{ a {{ b }}", { a = "x", b = "y" })"##,
        r##"kylver.template.render("empty {{   }}", { a = "x" })"##,
        &too_many_filters,
        &too_many_segments,
        &too_many_placeholders,
        output_bomb,
        &huge_template,
    ];
    for script in bad_templates {
        assert!(
            lua.load(script).eval::<String>().is_err(),
            "expected template script `{script}` to fail"
        );
    }
}

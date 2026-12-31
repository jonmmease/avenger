//! `avenger render` on copies of avenger-sql-project's fixture project: a chart to SVG, PDF, and
//! PNG at its natural size, `--size`, `--scale`, and `--color-scheme`, a chart of widgets, a
//! table of charts and
//! `--chart`, a table of text and an empty one, a cell of a Quarto document by number and by
//! label, `--all`, and the errors that stop a render.

use std::path::{Path, PathBuf};
use std::process::Command;

use crate::common;

/// A copy of the fixture project in a temporary directory, by its canonical root, with a chart
/// of a table of charts and a document of one labeled cell.
fn project() -> (tempfile::TempDir, PathBuf) {
    let (directory, root) = common::project();
    std::fs::write(
        root.join("charts/by-origin.av.sql"),
        "IMPORT MODULE vega_datasets; FROM vega_datasets.cars\n|> AGGREGATE COUNT(*) AS cars, mark_symbol(x => Horsepower, y => Miles_per_Gallon) AS chart GROUP BY Origin\n|> ORDER BY Origin\n",
    )
    .unwrap();
    std::fs::create_dir_all(root.join("reports")).unwrap();
    std::fs::write(
        root.join("reports/overview.av.qmd"),
        "# Report\n\n```{avenger-sql}\n#| label: fig-weather\nIMPORT MODULE summaries.*; FROM wet_days |> AGGREGATE mark_bar(x => weather, y => COUNT(*)) AS chart\n```\n",
    )
    .unwrap();
    (directory, root)
}

/// The exit status, standard output, and standard error of `avenger` with `args` in `directory`.
fn avenger(directory: &Path, args: &[&str]) -> (i32, String, String) {
    let output = Command::new(env!("CARGO_BIN_EXE_avenger"))
        .args(args)
        .current_dir(directory)
        .env("NO_COLOR", "1")
        .output()
        .unwrap();
    (
        output.status.code().unwrap(),
        String::from_utf8(output.stdout).unwrap(),
        String::from_utf8(output.stderr).unwrap(),
    )
}

/// The width and the height of an SVG, from its root's attributes.
fn svg_size(svg: &str) -> [f32; 2] {
    let root = &svg[..svg.find('>').unwrap()];
    let attribute = |name: &str| -> f32 {
        let start = root.find(&format!(" {name}=\"")).unwrap() + name.len() + 3;
        root[start..start + root[start..].find('"').unwrap()]
            .parse()
            .unwrap()
    };
    [attribute("width"), attribute("height")]
}

#[test]
fn inline_layout_and_text_decoration_follow_the_cascade() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    std::fs::write(root.join("avenger.toml"), "").unwrap();
    std::fs::write(
        root.join("boxes.av.sql"),
        "FROM UNNEST([1]) AS n |> SELECT layout(
        text_box('OK', classes=>['label'], background=>'#cedafa', border_color=>'#27396c'),
        classes=>['panel'], padding=>16, background=>'#eafffa',
        border_color=>'#307568', border_width=>3, border_radius=>12) AS chart;",
    )
    .unwrap();
    let render = || {
        let (code, _, error) = avenger(root, &["render", "boxes.av.sql", "-o", "boxes.svg"]);
        assert_eq!(code, 0, "{error}");
        std::fs::read_to_string(root.join("boxes.svg")).unwrap()
    };
    let plain = render();
    for color in ["#cedafa", "#27396c", "#eafffa", "#307568"] {
        assert!(plain.contains(color), "{color}");
    }
    assert!(plain.contains(r#"stroke-width="3""#));
    std::fs::create_dir(root.join("styles")).unwrap();
    std::fs::write(
        root.join("styles/main.css"),
        ".label { background: #efb277 !important; border-width: 4px }
         .panel { background: #994411; border-width: 0 !important }",
    )
    .unwrap();
    let styled = render();
    assert!(styled.contains("#efb277") && !styled.contains("#cedafa"));
    assert!(styled.contains("#eafffa") && !styled.contains("#994411"));
    assert!(!styled.contains("#307568") && styled.contains("#27396c"));
    assert!(styled.contains(r#"stroke-width="4""#));
}

#[test]
fn a_childless_layout_paints_a_swatch_in_flex_and_grid() {
    let directory = tempfile::tempdir().unwrap();
    let root = directory.path();
    std::fs::write(root.join("avenger.toml"), "").unwrap();
    std::fs::create_dir(root.join("styles")).unwrap();
    std::fs::write(
        root.join("styles/main.css"),
        ".swatch { padding:8px; background:#196a68; border:1px solid #e69131 }",
    )
    .unwrap();
    for mode in ["flex", "grid"] {
        let sql = format!(
            "FROM UNNEST([1]) AS n |> SELECT layout(
            item(layout(classes => ['swatch']), flex_basis => 40, flex_shrink => 0),
            layout(), display => '{mode}', grid_template_columns => [track(40), track()]
        ) AS chart;"
        );
        std::fs::write(root.join("swatch.av.sql"), sql).unwrap();
        let (code, _, error) = avenger(root, &["render", "swatch.av.sql", "-o", "swatch.svg"]);
        assert_eq!(code, 0, "{mode}: {error}");
        let svg = std::fs::read_to_string(root.join("swatch.svg")).unwrap();
        assert!(svg.contains("#196a68") && svg.contains("#e69131"), "{mode}");
        assert!(svg_size(&svg)[1] >= 16.);
    }
}

#[test]
fn natural_height_includes_controls_that_wrap_at_the_final_width() {
    let directory = tempfile::tempdir().unwrap();
    let root = directory.path();
    let report = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../examples/canvas/reports/signal.av.qmd#1"
    );
    let render = |extra: &[&str]| {
        let mut args = vec!["render", report, "-o", "signal.svg"];
        args.extend_from_slice(extra);
        let (code, _, error) = avenger(root, &args);
        assert_eq!(code, 0, "{error}");
        svg_size(&std::fs::read_to_string(root.join("signal.svg")).unwrap())
    };
    // The axis takes enough space to wrap the last checkbox above the player.
    let [width, height] = render(&[]);
    assert_eq!(height, render(&["--size", &format!("{width}x")])[1]);
}

#[test]
fn a_chart_renders_to_svg_and_pdf_at_its_size() {
    let (_directory, root) = project();
    let (status, stdout, stderr) = avenger(
        &root,
        &["render", "charts/origins.av.sql", "-o", "origins.svg"],
    );
    assert_eq!((status, stdout.as_str()), (0, "origins.svg\n"), "{stderr}");
    let svg = std::fs::read_to_string(root.join("origins.svg")).unwrap();
    assert!(svg.starts_with("<svg"));
    let natural = svg_size(&svg);
    assert!(natural[0] > 0.0 && natural[1] > 0.0, "{natural:?}");
    // The same chart renders the same.
    avenger(
        &root,
        &["render", "charts/origins.av.sql", "-o", "again.svg"],
    );
    assert_eq!(
        std::fs::read_to_string(root.join("again.svg")).unwrap(),
        svg
    );

    // `--size` sets the size, or one side of it.
    avenger(
        &root,
        &[
            "render",
            "charts/origins.av.sql",
            "-o",
            "sized.svg",
            "--size",
            "400x300",
        ],
    );
    let sized = std::fs::read_to_string(root.join("sized.svg")).unwrap();
    assert_eq!(svg_size(&sized), [400.0, 300.0]);
    avenger(
        &root,
        &[
            "render",
            "charts/origins.av.sql",
            "-o",
            "wide.svg",
            "--size",
            "500x",
        ],
    );
    let wide = std::fs::read_to_string(root.join("wide.svg")).unwrap();
    assert_eq!(svg_size(&wide)[0], 500.0);

    let (status, _, stderr) = avenger(
        &root,
        &["render", "charts/origins.av.sql", "-o", "origins.pdf"],
    );
    assert_eq!(status, 0, "{stderr}");
    assert!(std::fs::read(root.join("origins.pdf"))
        .unwrap()
        .starts_with(b"%PDF"));
}

/// A chart of widgets renders at the natural size of its widgets, each at its first value, and a
/// widget that a layer moves into its plot renders in the plot's guide area.
#[test]
fn a_chart_of_widgets_renders_at_its_natural_size() {
    let (_directory, root) = project();
    let write = |name: &str, text: &str| {
        std::fs::write(root.join(format!("charts/{name}.av.sql")), text).unwrap()
    };
    write(
        "controls",
        "DECLARE f STRUCT<low INT64, high INT64> WITH STREAM; DECLARE items ARRAY<STRING> WITH STREAM;\nIMPORT MODULE avenger.controls.*;\nIMPORT MODULE vega_datasets;\nFROM vega_datasets.cars\n|> AGGREGATE vconcat(\n    \
         range_slider(f, &f, Horsepower, id => 'power'),\n    \
         checkboxes(items, &items, Origin, id => 'origins'),\n   ) AS controls\n",
    );
    let plot = "IMPORT MODULE vega_datasets; FROM vega_datasets.cars\n|> AGGREGATE mark_symbol(x => Horsepower, y => Miles_per_Gallon) AS chart\n";
    write("plain", plot);
    write(
        "attached",
        "DECLARE query STRING DEFAULT '' WITH STREAM;\nIMPORT MODULE avenger.controls.text_input;\nIMPORT MODULE vega_datasets;\nFROM vega_datasets.cars\n|> WHERE query = '' OR Origin = query\n|> AGGREGATE mark_symbol(\n    \
         x => Horsepower,\n    \
         y => Miles_per_Gallon,\n    \
         controls => [text_input(query, &query, placeholder => 'Origin')],\n   ) AS chart\n",
    );
    let size = |name: &str| -> [f32; 2] {
        let chart = format!("charts/{name}.av.sql");
        let output = format!("{name}.svg");
        let (status, _, stderr) = avenger(&root, &["render", &chart, "-o", &output]);
        assert_eq!(status, 0, "{name}: {stderr}");
        svg_size(&std::fs::read_to_string(root.join(&output)).unwrap())
    };
    let (controls, plain, attached) = (size("controls"), size("plain"), size("attached"));
    // The panel takes the size of its two widgets, which is less than the size of a plot.
    assert!(0.0 < controls[0] && controls[0] < plain[0], "{controls:?}");
    assert!(0.0 < controls[1] && controls[1] < plain[1], "{controls:?}");
    // The slider of the layer stands above its plot, which keeps its width.
    assert_eq!(attached[0], plain[0]);
    assert!(attached[1] > plain[1], "{attached:?} {plain:?}");

    // The image of the panel holds the drawing of its widgets on the background.
    let args = ["render", "charts/controls.av.sql", "-o", "controls.png"];
    let (status, _, stderr) = avenger(&root, &args);
    assert_eq!(status, 0, "{stderr}");
    let image = image::open(root.join("controls.png")).unwrap().to_rgba8();
    assert_eq!(
        [image.width() as f32, image.height() as f32],
        [controls[0].trunc(), controls[1].trunc()]
    );
    let background = image.get_pixel(0, image.height() - 1).0;
    let drawn = (image.pixels().filter(|pixel| pixel.0 != background)).count();
    assert!(drawn > 500, "{drawn} pixels differ from the background");
}

/// A widget of a variable renders at the `DEFAULT` of its variable, which an image has as its
/// value, and the chart beside it reads the same value.
#[test]
fn a_widget_of_a_variable_renders_at_the_default_of_its_variable() {
    let (_directory, root) = project();
    let script = |bins: i64, heavy: &str| {
        format!(
            "DECLARE bins INT64 DEFAULT {bins} WITH STREAM;
DECLARE power STRUCT<low INT64, high INT64> DEFAULT (80, 160) WITH STREAM;
DECLARE origins ARRAY<STRING> DEFAULT ['Japan', 'USA'] WITH STREAM;
DECLARE cyl INT64 DEFAULT 4 WITH STREAM;
DECLARE heavy BOOL DEFAULT {heavy} WITH STREAM;
IMPORT MODULE avenger.controls.*;

IMPORT MODULE vega_datasets; FROM vega_datasets.cars
|> AGGREGATE hconcat(
    vconcat(
        slider(bins, &bins, domain => [5, 50], step => 5),
        range_slider(power, &power, Horsepower),
        checkboxes(origins, &origins, Origin),
        radio(cyl, &cyl, Cylinders, clear_label => 'All'),
        checkbox(heavy, &heavy, label => 'Heavy cars'),
    ),
    mark_bar(x => bin(Horsepower, maxbins => bins), y => COUNT(*)),
   ) AS chart
"
        )
    };
    let render = |name: &str, text: String| -> image::RgbaImage {
        std::fs::write(root.join(format!("charts/{name}.av.sql")), text).unwrap();
        let chart = format!("charts/{name}.av.sql");
        let output = format!("{name}.png");
        let args = ["render", &chart, "-o", &output, "--size", "640x320"];
        let (status, _, stderr) = avenger(&root, &args);
        assert_eq!(status, 0, "{name}: {stderr}");
        image::open(root.join(&output)).unwrap().to_rgba8()
    };
    let ten = render("ten", script(10, "TRUE"));
    let again = render("again", script(10, "TRUE"));
    let forty = render("forty", script(40, "TRUE"));
    let light = render("light", script(10, "FALSE"));
    assert_eq!(ten.dimensions(), (640, 320));
    // The pixels that differ between two images, in the left half, which holds the panel of the
    // widgets, and in the right half, which holds bars.
    let differ = |other: &image::RgbaImage| -> [usize; 2] {
        let half = ten.width() / 2;
        let mut counts = [0, 0];
        for (x, y, pixel) in ten.enumerate_pixels() {
            if pixel != other.get_pixel(x, y) {
                counts[usize::from(x >= half)] += 1;
            }
        }
        counts
    };
    // One script draws one image.
    assert_eq!(differ(&again), [0, 0]);
    // The thumb of the slider moves with the `DEFAULT`, and the bars take its number of bins.
    let [panel, bars] = differ(&forty);
    assert!(panel > 50 && bars > 500, "{panel} and {bars} pixels differ");
    // The check box draws unchecked, and the bars, which read no `heavy`, stay.
    let [panel, bars] = differ(&light);
    assert!(panel > 20 && bars == 0, "{panel} and {bars} pixels differ");
}

#[test]
fn a_png_takes_the_scale_and_the_background_of_the_color_scheme() {
    let (_directory, root) = project();
    let args = [
        "render",
        "charts/origins.av.sql",
        "-o",
        "dark.png",
        "--scale",
        "2",
        "--color-scheme",
        "dark",
    ];
    let (status, _, stderr) = avenger(&root, &args);
    assert_eq!(status, 0, "{stderr}");
    avenger(
        &root,
        &["render", "charts/origins.av.sql", "-o", "natural.svg"],
    );
    let natural = svg_size(&std::fs::read_to_string(root.join("natural.svg")).unwrap());
    let image = image::open(root.join("dark.png")).unwrap().to_rgba8();
    // The canvas's pixels are the size times the scale, to a pixel.
    let near = |pixels: u32, size: f32| (pixels as f32 - size * 2.0).abs() <= 1.0;
    assert!(
        near(image.width(), natural[0]),
        "{} {natural:?}",
        image.width()
    );
    assert!(
        near(image.height(), natural[1]),
        "{} {natural:?}",
        image.height()
    );
    // The corner is the background of the dark color scheme.
    assert_eq!(image.get_pixel(0, image.height() - 1).0, [30, 30, 30, 255]);
}

#[test]
fn a_result_of_several_charts_renders_as_a_table_and_chart_picks_one() {
    let (_directory, root) = project();
    let (status, _, stderr) = avenger(
        &root,
        &["render", "charts/by-origin.av.sql", "-o", "table.svg"],
    );
    assert_eq!(status, 0, "{stderr}");
    let table = svg_size(&std::fs::read_to_string(root.join("table.svg")).unwrap());
    let (status, _, stderr) = avenger(
        &root,
        &[
            "render",
            "charts/by-origin.av.sql",
            "-o",
            "one.svg",
            "--chart",
            "2",
        ],
    );
    assert_eq!(status, 0, "{stderr}");
    let one = svg_size(&std::fs::read_to_string(root.join("one.svg")).unwrap());
    // The table holds the three charts, one above another, with their text columns beside them.
    assert!(
        table[0] > one[0] && table[1] > 3.0 * one[1],
        "{table:?} {one:?}"
    );

    // `--size` is the size of each chart of the table, and `--rows` caps the rows.
    let (status, _, stderr) = avenger(
        &root,
        &[
            "render",
            "charts/by-origin.av.sql",
            "-o",
            "cells.svg",
            "--size",
            "200x100",
            "--rows",
            "2",
        ],
    );
    assert_eq!(status, 0);
    assert!(stderr.contains("shows 2 of 3 rows"), "{stderr}");
    let cells = svg_size(&std::fs::read_to_string(root.join("cells.svg")).unwrap());
    assert!(
        cells[1] > 2.0 * 100.0 && cells[1] < 3.0 * 100.0 + 120.0,
        "{cells:?}"
    );

    // A row past the table, and a column that is no column of charts.
    let (status, stdout, _) = avenger(
        &root,
        &[
            "render",
            "charts/by-origin.av.sql",
            "-o",
            "x.svg",
            "--chart",
            "9",
        ],
    );
    assert_eq!(status, 1);
    assert!(stdout.contains("the rows are 1 to 3"), "{stdout}");
    let (status, stdout, _) = avenger(
        &root,
        &[
            "render",
            "charts/by-origin.av.sql",
            "-o",
            "x.svg",
            "--chart",
            "1.cars",
        ],
    );
    assert_eq!(status, 1);
    assert!(stdout.contains("no column of charts `cars`"), "{stdout}");
}

#[test]
fn a_result_without_charts_renders_as_a_table_of_text_lines() {
    let (_directory, root) = project();
    std::fs::write(
        root.join("charts/rows.av.sql"),
        "IMPORT MODULE vega_datasets; FROM vega_datasets.cars\n|> AGGREGATE COUNT(*) AS cars GROUP BY Origin\n|> ORDER BY Origin\n",
    )
    .unwrap();
    std::fs::write(
        root.join("charts/none.av.sql"),
        "IMPORT MODULE vega_datasets; FROM vega_datasets.cars |> WHERE FALSE |> SELECT Name, Origin\n",
    )
    .unwrap();
    let (status, _, stderr) = avenger(&root, &["render", "charts/rows.av.sql", "-o", "rows.svg"]);
    assert_eq!(status, 0, "{stderr}");
    let rows = svg_size(&std::fs::read_to_string(root.join("rows.svg")).unwrap());
    // A header and three rows, each one line of text tall with its padding.
    let line = rows[1] / 4.0;
    assert!(line > 12.0 && line < 30.0, "{rows:?}");
    // An empty result shows its header and that it has no rows.
    let (status, _, stderr) = avenger(&root, &["render", "charts/none.av.sql", "-o", "none.svg"]);
    assert_eq!(status, 0, "{stderr}");
    let none = svg_size(&std::fs::read_to_string(root.join("none.svg")).unwrap());
    assert!((none[1] - 2.0 * line).abs() < 1.0, "{none:?} {line}");
    // `--chart` picks no chart from a table without one.
    let (status, stdout, _) = avenger(
        &root,
        &[
            "render",
            "charts/rows.av.sql",
            "-o",
            "x.svg",
            "--chart",
            "1",
        ],
    );
    assert_eq!(status, 1);
    assert!(
        stdout.contains("the result has no column of charts"),
        "{stdout}"
    );
}

#[test]
fn broken_imports_do_not_hide_other_diagnostics_or_stop_the_batch() {
    let (_directory, root) = project();
    std::fs::write(root.join("styles/broken.css"), "mark { fill: ; }\n").unwrap();
    let valid = std::fs::read_to_string(root.join("charts/by-origin.av.sql")).unwrap();
    let imports = "IMPORT STYLESHEET 'missing.css'; IMPORT STYLESHEET 'broken.css'; IMPORT STYLESHEET 'broken.css';";
    std::fs::write(root.join("charts/a.av.sql"), format!("{imports}\n{valid}")).unwrap();
    std::fs::write(root.join("charts/b.av.sql"), "FROM one_row |> SELECT nope").unwrap();
    let (status, stdout, stderr) = avenger(&root, &["check", "--json"]);
    assert_eq!(status, 1, "{stderr}");
    let value: serde_json::Value = serde_json::from_str(&stdout).unwrap();
    let diagnostics = value["diagnostics"].as_array().unwrap();
    for (path, message) in [
        ("charts/a.av.sql", "missing.css"),
        ("charts/b.av.sql", "nope"),
        ("styles/broken.css", ""),
    ] {
        let hits: Vec<_> = diagnostics
            .iter()
            .filter(|d| d["path"] == path && d["message"].as_str().unwrap().contains(message))
            .collect();
        assert!(!hits.is_empty(), "{stdout}");
        assert_eq!(
            hits.iter().filter(|d| **d == hits[0]).count(),
            1,
            "{stdout}"
        );
        assert!(hits[0]["range"].is_object(), "{stdout}");
    }
    let (status, reports, stderr) =
        avenger(&root, &["render", "--all", "-o", "all", "--format", "svg"]);
    assert_eq!(status, 1, "{stderr}");
    assert!(reports.contains("missing.css"), "{reports}");
    assert_eq!(reports.matches("charts/a.av.sql:").count(), 1, "{reports}");
    assert!(
        root.join("all/charts-by-origin.av.sql.svg").is_file(),
        "{stderr}"
    );
    assert!(!root.join("all/charts-a.av.sql.svg").exists());
}

#[test]
fn a_cell_renders_by_its_number_or_its_label_and_all_renders_each_chart() {
    let (_directory, root) = project();
    for cell in [
        "reports/overview.av.qmd#1",
        "reports/overview.av.qmd#fig-weather",
        "reports/overview.av.qmd",
    ] {
        let (status, _, stderr) = avenger(&root, &["render", cell, "-o", "cell.svg"]);
        assert_eq!(status, 0, "{cell}: {stderr}");
    }
    let (status, _, stderr) = avenger(
        &root,
        &[
            "render",
            "reports/overview.av.qmd#fig-none",
            "-o",
            "cell.svg",
        ],
    );
    assert_eq!(status, 2);
    assert!(
        stderr.contains("no `{avenger-sql}` cell `fig-none`"),
        "{stderr}"
    );

    let (status, stdout, stderr) =
        avenger(&root, &["render", "--all", "-o", "all", "--format", "svg"]);
    assert_eq!(status, 0, "{stderr}");
    let mut written: Vec<&str> = stdout.lines().collect();
    written.sort();
    assert_eq!(
        written,
        [
            "all/charts-by-origin.av.sql.svg",
            "all/charts-origins.av.sql.svg",
            "all/charts-weather-warm-days.av.sql.svg",
            "all/reports-linked-cars.av.qmd-1.svg",
            "all/reports-linked-cars.av.qmd-2.svg",
            "all/reports-linked-cars.av.qmd-3.svg",
            "all/reports-linked-cars.av.qmd-4.svg",
            "all/reports-linked-cars.av.qmd-5.svg",
            "all/reports-overview.av.qmd-1.svg",
        ]
    );
}

#[test]
fn errors_stop_a_render() {
    let (_directory, root) = project();
    // The script's errors, as `check` reports them.
    std::fs::write(
        root.join("charts/bad.av.sql"),
        "IMPORT MODULE vega_datasets; FROM vega_datasets.cars\n|> SELECT nope\n",
    )
    .unwrap();
    let (status, stdout, _) = avenger(&root, &["render", "charts/bad.av.sql", "-o", "bad.svg"]);
    assert_eq!(status, 1);
    assert!(
        stdout.starts_with("charts/bad.av.sql:2:11: error: Unrecognized name: nope"),
        "{stdout}"
    );
    // An image of no known format, a mode that the chart lacks, and a size of no number.
    let usage = [
        vec!["render", "charts/origins.av.sql", "-o", "origins.gif"],
        vec![
            "render",
            "charts/origins.av.sql",
            "-o",
            "o.svg",
            "--mode",
            "zoom",
        ],
        vec![
            "render",
            "charts/origins.av.sql",
            "-o",
            "o.svg",
            "--size",
            "big",
        ],
    ];
    for args in usage {
        let (status, _, stderr) = avenger(&root, &args);
        assert_eq!(status, 2, "{args:?}: {stderr}");
    }
}

#[test]
fn a_statement_at_a_line_renders_its_rows_as_a_table() {
    let (_directory, root) = project();
    std::fs::write(
        root.join("charts/steps.av.sql"),
        "IMPORT MODULE vega_datasets; CREATE TABLE origins AS (\n  FROM vega_datasets.cars\n  |> AGGREGATE COUNT(*) AS cars GROUP BY Origin\n);\nFROM origins |> AGGREGATE mark_bar(x => Origin, y => cars) AS chart\n",
    )
    .unwrap();
    let (status, _, stderr) = avenger(
        &root,
        &["render", "charts/steps.av.sql:2", "-o", "origins.svg"],
    );
    assert_eq!(status, 0, "{stderr}");
    let svg = std::fs::read_to_string(root.join("origins.svg")).unwrap();
    // The table's rows: the counts of cars print as text, where the script's chart has bars.
    assert!(svg.contains(">254<") && svg.contains(">79<"), "{svg}");
    let (status, _, _) = avenger(&root, &["render", "charts/steps.av.sql", "-o", "chart.svg"]);
    assert_eq!(status, 0);
    let chart = std::fs::read_to_string(root.join("chart.svg")).unwrap();
    assert!(!chart.contains(">254<"));
}

#[test]
fn a_project_with_data_root_dot_reads_its_own_files() {
    let directory = tempfile::tempdir().unwrap();
    let root = directory.path();
    std::fs::write(root.join("avenger.toml"), "[data]\nroot='.'").unwrap();
    std::fs::write(root.join("sales.csv"), "region,total\neast,3\nwest,5\n").unwrap();
    let script = "CREATE EXTERNAL TABLE sales OPTIONS (format = 'csv', uris = ['sales.csv']);\nFROM sales |> AGGREGATE mark_bar(x => region, y => SUM(total)) AS chart;\n";
    std::fs::write(root.join("sales.av.sql"), script).unwrap();
    // The URI is relative to the directory of the script, whatever the working directory is.
    let elsewhere = tempfile::tempdir().unwrap();
    let file = root.join("sales.av.sql");
    let out = elsewhere.path().join("sales.svg");
    let (status, stdout, stderr) = avenger(
        elsewhere.path(),
        &["render", file.to_str().unwrap(), "-o", "sales.svg"],
    );
    assert_eq!(status, 0, "{stdout}{stderr}");
    let svg = std::fs::read_to_string(&out).unwrap();
    assert!(svg.starts_with("<svg") && svg.contains("east"), "{svg}");

    // A cell of a project document reads them too.
    let document = format!("# Sales\n\n```{{avenger-sql}}\n{script}```\n");
    std::fs::write(root.join("report.av.qmd"), document).unwrap();
    let (status, stdout, stderr) = avenger(root, &["render", "report.av.qmd#1", "-o", "cell.svg"]);
    assert_eq!(status, 0, "{stdout}{stderr}");
    let svg = std::fs::read_to_string(root.join("cell.svg")).unwrap();
    assert!(svg.contains("west"), "{svg}");
}

/// A chart script of one image mark whose image is `image`.
fn image_chart(image: &str) -> String {
    format!("FROM UNNEST([STRUCT(1 AS x, 1 AS y)]) |> AGGREGATE mark_image(x => x, y => y, image => '{image}', width => 40, height => 40) AS chart\n")
}

#[test]
fn a_jpeg_draws_from_the_configured_image_root() {
    let directory = tempfile::tempdir().unwrap();
    let root = directory.path();
    std::fs::write(
        root.join("avenger.toml"),
        "[project]\nname = 'shop'\n[data]\nroot = 'raw'\n[images]\nroot = 'assets/photos'\n",
    )
    .unwrap();
    std::fs::create_dir_all(root.join("assets/photos")).unwrap();
    image::RgbImage::from_pixel(8, 8, image::Rgb([255, 0, 0]))
        .save(root.join("assets/photos/logo.jpg"))
        .unwrap();
    std::fs::write(root.join("logo.av.sql"), image_chart("logo.jpg")).unwrap();
    let (status, _, stderr) = avenger(root, &["render", "logo.av.sql", "-o", "logo.svg"]);
    assert!(status == 0 && stderr.is_empty(), "{stderr}");
    let svg = std::fs::read_to_string(root.join("logo.svg")).unwrap();
    assert!(svg.contains("href=\"data:image/png;base64,"));
}

#[test]
fn an_image_mark_draws_from_the_image_root() {
    let directory = tempfile::tempdir().unwrap();
    let root = directory.path().canonicalize().unwrap();
    std::fs::create_dir_all(root.join("images/logos")).unwrap();
    std::fs::create_dir_all(root.join("charts")).unwrap();
    std::fs::write(root.join("avenger.toml"), "[project]\nname = \"shop\"\n").unwrap();
    let red = image::Rgba([255, 0, 0, 255]);
    let logo = image::RgbaImage::from_pixel(8, 8, red);
    logo.save(root.join("images/logos/red.png")).unwrap();
    std::fs::write(
        root.join("charts/logo.av.sql"),
        image_chart("logos/red.png"),
    )
    .unwrap();
    std::fs::write(
        root.join("charts/none.av.sql"),
        image_chart("logos/none.png"),
    )
    .unwrap();
    let picture = r#"href="data:image/png;base64,"#;

    // The SVG holds the picture of the file. The program's caches are under a directory of the
    // test, and the disk cache of images keeps no file of the project.
    let home = tempfile::tempdir().unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_avenger"))
        .args(["render", "charts/logo.av.sql", "-o", "logo.svg"])
        .current_dir(&root)
        .env("HOME", home.path())
        .env("XDG_CACHE_HOME", home.path())
        .env("LOCALAPPDATA", home.path())
        .output()
        .unwrap();
    let stderr = String::from_utf8(output.stderr).unwrap();
    assert!(output.status.success() && stderr.is_empty(), "{stderr}");
    let svg = std::fs::read_to_string(root.join("logo.svg")).unwrap();
    assert!(svg.contains(picture), "{svg}");
    assert_eq!(std::fs::read_dir(home.path()).unwrap().count(), 0);

    let file = root.join("images/logos/red.png");
    let url = lsp_types::Url::from_file_path(&file).unwrap();
    for path in [
        url.as_str(),
        file.to_str().unwrap(),
        "../images/logos/red.png",
    ] {
        std::fs::write(root.join("charts/file.av.sql"), image_chart(path)).unwrap();
        let (status, _, stderr) =
            avenger(&root, &["render", "charts/file.av.sql", "-o", "file.svg"]);
        assert!(status == 0 && stderr.contains("image root"), "{stderr}");
        assert!(!std::fs::read_to_string(root.join("file.svg"))
            .unwrap()
            .contains(picture));
    }

    // A file that does not exist is a warning with its path in the project, and its mark draws
    // without a picture.
    let (status, _, stderr) = avenger(&root, &["render", "charts/none.av.sql", "-o", "none.svg"]);
    assert_eq!(status, 0, "{stderr}");
    assert_eq!(
        stderr,
        "warning: the image 'logos/none.png' does not draw: no file 'images/logos/none.png' in the project\n"
    );
    let svg = std::fs::read_to_string(root.join("none.svg")).unwrap();
    assert!(!svg.contains(picture), "{svg}");

    // The PNG shows the pixels of the file.
    let (status, _, stderr) = avenger(&root, &["render", "charts/logo.av.sql", "-o", "logo.png"]);
    assert!(status == 0 && stderr.is_empty(), "{stderr}");
    let drawn = image::open(root.join("logo.png")).unwrap().to_rgba8();
    assert!(drawn.pixels().any(|pixel| *pixel == red));
}

#[test]
fn failed_http_images_warn_once_across_charts_without_failing_render() {
    use std::io::{BufRead, Write};
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}/gone.png", listener.local_addr().unwrap());
    let server = std::thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        let mut request = std::io::BufReader::new(&stream);
        let mut line = String::new();
        while request.read_line(&mut line).unwrap() > 0 {
            if line == "\r\n" {
                break;
            }
            line.clear();
        }
        stream
            .write_all(b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
            .unwrap();
    });
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    std::fs::create_dir(root.join("charts")).unwrap();
    std::fs::write(root.join("avenger.toml"), "[project]\nname = 'shop'\n").unwrap();
    let chart = format!(
        "FROM UNNEST([STRUCT(1 AS x, 1 AS y)]) |> AGGREGATE
        mark_image(x => x, y => y, image => '{url}') AS chart,
        mark_image(x => x, y => y, image => '{url}') AS other"
    );
    std::fs::write(root.join("charts/broken.av.sql"), chart).unwrap();
    let (status, _, stderr) = avenger(
        root,
        &["render", "charts/broken.av.sql", "-o", "broken.svg"],
    );
    assert_eq!(status, 0, "{stderr}");
    assert_eq!(stderr.matches("warning: the image").count(), 1, "{stderr}");
    assert!(stderr.contains(&url) && stderr.contains("404"), "{stderr}");
    server.join().unwrap();
}

#[test]
fn png_scale_is_validated_before_rendering() {
    let (_directory, root) = project();
    for bad in ["0", "-1", "NaN", "inf"] {
        for (target, out) in [("--all", "batch"), ("charts/origins.av.sql", "bad.png")] {
            let (status, _, stderr) = avenger(
                &root,
                &["render", target, "-o", out, &format!("--scale={bad}")],
            );
            assert_eq!(status, 2, "{stderr}");
            assert!(stderr.contains("PNG scale"), "{stderr}");
            assert!(!root.join(out).exists());
        }
    }
    let (status, _, stderr) = avenger(
        &root,
        &[
            "render",
            "charts/origins.av.sql",
            "-o",
            "fractional.png",
            "--size",
            "200.5x70.5",
            "--scale",
            "1.5",
        ],
    );
    assert_eq!(status, 0, "{stderr}");
    assert_eq!(
        image::image_dimensions(root.join("fractional.png")).unwrap(),
        (300, 105)
    );
}

#[test]
fn batch_png_includes_chart_tables_and_continues_after_a_failure() {
    let (_directory, root) = project();
    let batch = |dir: &str| avenger(&root, &["render", "--all", "-o", dir]);
    let (status, stdout, stderr) = batch("all");
    assert_eq!(status, 0, "{stderr}");
    assert_eq!(stdout.lines().count(), 9);
    for path in stdout.lines() {
        image::open(root.join(path)).unwrap();
    }
    let table = "charts-by-origin.av.sql.png";
    let expected = std::fs::read(root.join("all").join(table)).unwrap();
    std::fs::write(root.join("charts/bad.av.sql"), "FROM missing_table\n").unwrap();
    let (status, _, stderr) = batch("partial");
    assert_eq!(status, 1, "{stderr}");
    assert!(!root.join("partial/charts-bad.av.sql.png").exists());
    assert_eq!(
        std::fs::read(root.join("partial").join(table)).unwrap(),
        expected
    );
}

/// A wide, shallow page fits the CPU surface limit but exceeds WGPU's default
/// texture width. Both paths can be checked without initializing an adapter.
#[test]
fn wgpu_is_opt_in_and_png_only() {
    let (_directory, root) = project();
    let chart = "charts/origins.av.sql";
    let args = ["render", chart, "-o", "wide.png", "--size", "9000x128"];
    let (status, _, stderr) = avenger(&root, &args);
    assert_eq!(status, 0, "{stderr}");
    assert_eq!(
        image::image_dimensions(root.join("wide.png")).unwrap(),
        (9000, 128)
    );

    let (status, _, stderr) = avenger(
        &root,
        &[
            "render",
            chart,
            "-o",
            "large.png",
            "--size",
            "9000x128",
            "--wgpu",
        ],
    );
    assert_eq!(status, 2, "{stderr}");
    assert!(stderr.contains("invalid WGPU PNG size"), "{stderr}");
    assert!(!root.join("large.png").exists());

    for args in [
        &["render", chart, "-o", "plot.svg", "--wgpu"][..],
        &[
            "render", "--all", "-o", "batch", "--format", "pdf", "--wgpu",
        ],
    ] {
        let (status, _, stderr) = avenger(&root, args);
        assert_eq!(status, 2, "{stderr}");
        assert!(stderr.contains("`--wgpu` requires PNG"), "{stderr}");
        assert!(!root.join(args[3]).exists());
    }
}

/// Run separately on machines with an adapter. The default CPU tests always run.
#[test]
#[ignore = "requires a WGPU adapter"]
fn wgpu_png_exports_a_chart_and_a_batch() {
    let (_directory, root) = project();
    let (status, _, stderr) = avenger(
        &root,
        &[
            "render",
            "charts/origins.av.sql",
            "-o",
            "dark.png",
            "--wgpu",
            "--size",
            "320x180",
            "--scale",
            "1.5",
            "--color-scheme",
            "dark",
        ],
    );
    assert_eq!(status, 0, "{stderr}");
    let image = image::open(root.join("dark.png")).unwrap().to_rgba8();
    assert_eq!(image.dimensions(), (480, 270));
    assert_eq!(image.get_pixel(0, 269).0, [30, 30, 30, 255]);
    assert!(image.pixels().any(|pixel| pixel.0 != [30, 30, 30, 255]));

    let (status, stdout, stderr) = avenger(&root, &["render", "--all", "--wgpu", "-o", "batch"]);
    assert_eq!(status, 0, "{stderr}");
    assert_eq!(stdout.lines().count(), 9);
    for path in stdout.lines() {
        image::open(root.join(path)).unwrap();
    }
}

#[test]
fn component_default_css_renders_and_missing_module_css_reports_on_module() {
    let (_directory, root) = project();
    std::fs::create_dir_all(root.join("modules/team")).unwrap();
    std::fs::write(
        root.join("modules/team/common.css"),
        ":root { --badge-fill: #00aa55; }\n",
    )
    .unwrap();
    std::fs::write(
        root.join("modules/team/badge.css"),
        "mark { fill: var(--badge-fill); }\n",
    )
    .unwrap();
    std::fs::write(
        root.join("modules/team/ui.av.sql"),
        "MODULE team.ui OPTIONS (stylesheet = './common.css');
         CREATE PUBLIC COMPONENT badge() OPTIONS (stylesheet = './badge.css') BEGIN
             FROM UNNEST([STRUCT(1 AS x, 2 AS y)]) |> AGGREGATE mark_bar(x => x, y => y) AS chart;
         END;\n",
    )
    .unwrap();
    std::fs::write(
        root.join("charts/use_badge.av.sql"),
        "IMPORT MODULE team.ui; FROM one_row |> SELECT ui.badge() AS chart;\n",
    )
    .unwrap();
    let (status, stdout, stderr) = avenger(
        &root,
        &["render", "charts/use_badge.av.sql", "-o", "badge.svg"],
    );
    assert_eq!(status, 0, "{stdout}{stderr}");
    let svg = std::fs::read_to_string(root.join("badge.svg")).unwrap();
    assert!(svg.contains("#00aa55") || svg.contains("00aa55"), "{svg}");

    // Author CSS overrides component default CSS.
    std::fs::write(
        root.join("styles/override.css"),
        "mark { fill: #cc0000; }\n",
    )
    .unwrap();
    std::fs::write(
        root.join("charts/use_badge_override.av.sql"),
        "IMPORT STYLESHEET 'override.css'; IMPORT MODULE team.ui; FROM one_row |> SELECT ui.badge() AS chart;\n",
    )
    .unwrap();
    let (status, stdout, stderr) = avenger(
        &root,
        &[
            "render",
            "charts/use_badge_override.av.sql",
            "-o",
            "override.svg",
        ],
    );
    assert_eq!(status, 0, "{stdout}{stderr}");
    let svg = std::fs::read_to_string(root.join("override.svg")).unwrap();
    assert!(svg.contains("#cc0000") || svg.contains("cc0000"), "{svg}");

    // Missing module stylesheet is reported on the module file, not duplicated at chart line 1.
    std::fs::write(
        root.join("modules/team/ui.av.sql"),
        "MODULE team.ui OPTIONS (stylesheet = './missing.css');
         CREATE PUBLIC COMPONENT badge() BEGIN
             FROM UNNEST([STRUCT(1 AS x, 2 AS y)]) |> AGGREGATE mark_bar(x => x, y => y) AS chart;
         END;\n",
    )
    .unwrap();
    let (status, stdout, stderr) = avenger(&root, &["check", "--json"]);
    assert_eq!(status, 1, "{stderr}");
    let value: serde_json::Value = serde_json::from_str(&stdout).unwrap();
    let diagnostics = value["diagnostics"].as_array().unwrap();
    let module_hits: Vec<_> = diagnostics
        .iter()
        .filter(|d| {
            d["path"] == "modules/team/ui.av.sql"
                && d["message"].as_str().unwrap().contains("missing.css")
        })
        .collect();
    assert_eq!(module_hits.len(), 1, "{stdout}");
    let chart_hits: Vec<_> = diagnostics
        .iter()
        .filter(|d| {
            d["path"] == "charts/use_badge.av.sql"
                && d["message"].as_str().unwrap().contains("missing.css")
        })
        .collect();
    assert!(chart_hits.is_empty(), "{stdout}");
}

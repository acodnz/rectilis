// SPDX-License-Identifier: MIT OR Apache-2.0
//! The files a command reads and the files it writes, for every command in one table, and the
//! rules over them ([`rectilis_index::outputs`]): no write may name a file the command reads, nor
//! a file another of its writes names, and none may replace or add to a file that holds
//! something other than what it writes. A path is built by whoever runs the command, often a
//! script or an agent, and a wrong one must be refused before anything is read rather than found
//! afterwards in place of a layout, an index or a list.
use std::path::{Path, PathBuf};

use rectilis_index::findings::review_path;
use rectilis_index::layout_ops::recipe::Recipe;
use rectilis_index::outputs::{FileId, Kind};
use rectilis_index::store::index_files;
use rectilis_index::view::{View, ViewList, full_path};

use crate::args::{Command, Global, RenderArgs, ResultsAction};
use crate::cmd::render::{PICTURES_RECORD, picture_name};
use crate::cmd::{CliError, in_index_dir, index_for};
use crate::output::refuse_write;

/// What a command reads and writes, each path with what it is, as an error names it.
#[derive(Default)]
pub struct Files {
    reads: Vec<(PathBuf, String)>,
    /// Each with what it writes, or `None` for a lock, which is made but never written to.
    writes: Vec<(PathBuf, String, Option<Kind>)>,
    /// `--index-dir`, which must be a folder when it is there.
    index_dir: Option<PathBuf>,
    /// `--overwrite`: a layout output may replace a layout.
    overwrite: bool,
}

impl Files {
    /// Every file `command` reads and writes. A view document or a list is read here to learn the
    /// layouts it names; one that cannot be read adds nothing, and the command says why it cannot
    /// be read.
    pub fn of(command: &Command, g: &Global) -> Files {
        let mut f = Files {
            index_dir: g.index_dir.clone(),
            overwrite: g.overwrite,
            ..Files::default()
        };
        if let Some(map) = &g.layer_map {
            f.read(map, "the layer map");
        }
        let first = |g: &Global, file: &Path| index_for(g, file).ok().flatten();
        let second = |g: &Global, file: &Path| in_index_dir(g, file).ok().flatten();
        match command {
            Command::Index(a) => f.layout(&a.file, "the layout", first(g, &a.file), true),
            Command::Info(a) => f.layout(&a.file, "the layout", first(g, &a.file), false),
            Command::Stats(a) => f.layout(&a.file, "the layout", first(g, &a.file), true),
            Command::Measure(a) => f.layout(&a.file, "the layout", first(g, &a.file), true),
            Command::Clip(a) => {
                f.layout(&a.file, "the layout", first(g, &a.file), true);
                f.write(&a.out, "--out", Kind::Layout);
            }
            Command::Filter(a) => {
                f.layout(&a.file, "the layout", first(g, &a.file), true);
                f.write(&a.out, "--out", Kind::Layout);
            }
            Command::Rewrite(a) => {
                let builds = a.bounding_boxes;
                f.layout(&a.file, "the layout", first(g, &a.file), builds);
                f.write(&a.out, "--out", Kind::Layout);
            }
            Command::Apply(a) => {
                f.read(&a.recipe, "the recipe");
                if let Ok(recipe) = Recipe::read(&a.recipe) {
                    let single = recipe.inputs.len() == 1;
                    for (n, input) in recipe.inputs.iter().enumerate() {
                        let named = if single {
                            first(g, &input.path)
                        } else {
                            second(g, &input.path)
                        };
                        f.layout(&input.path, &format!("input {}", n + 1), named, true);
                    }
                    f.write(&recipe.output.path, "the output", Kind::Layout);
                    f.overwrite |= recipe.output.overwrite;
                }
            }
            Command::Render(a) => f.render(a, g),
            Command::View(a) => {
                f.layout(&a.file, "the layout", first(g, &a.file), true);
                if let Some(other) = &a.against {
                    f.layout(other, "the second layout", second(g, other), true);
                }
                if let Some(lyp) = &a.lyp {
                    f.read(lyp, "the layer properties file");
                }
                f.write_opt(a.out.as_deref(), "--out", Kind::View);
                f.write_opt(a.add.as_deref(), "--add", Kind::ViewList);
            }
            Command::Diff(a) => {
                if let Some(map) = a
                    .first_map
                    .as_deref()
                    .filter(|m| !m.trim_start().starts_with('{'))
                {
                    f.read(Path::new(map), "the layer map of --first-map");
                }
                f.layout(&a.first, "the first layout", second(g, &a.first), true);
                f.layout(&a.second, "the second layout", second(g, &a.second), true);
                f.write_opt(a.out.as_deref(), "--out", Kind::Layout);
                f.write_opt(a.out_inner.as_deref(), "--out-inner", Kind::Layout);
                f.write_opt(a.findings.as_deref(), "--findings", Kind::Findings);
            }
            Command::Check(a) => {
                f.layout(&a.file, "the layout", first(g, &a.file), true);
                if let Some(w) = &a.waivers {
                    f.read(w, "the waivers");
                }
                f.write_opt(a.findings.as_deref(), "--findings", Kind::Findings);
            }
            Command::Compare(a) => {
                f.read(&a.before, "the earlier findings");
                f.read(&a.after, "the later findings");
                f.write_opt(a.groups.as_deref(), "--groups", Kind::Groups);
            }
            Command::Replay(a) => f.read(&a.session, "the session"),
            Command::Results(a) => match &a.action {
                ResultsAction::Import(i) => {
                    f.read(&i.file, "the results");
                    f.write(&i.out, "--out", Kind::Findings);
                    f.write(
                        &review_path(&i.out),
                        "the review beside --out",
                        Kind::Review,
                    );
                }
                ResultsAction::Export(e) => {
                    f.read(&e.findings, "the findings");
                    f.read(&review_path(&e.findings), "the review beside the findings");
                    f.write(&e.out, "--out", Kind::Results);
                }
            },
        }
        f
    }

    fn render(&mut self, a: &RenderArgs, g: &Global) {
        if let Some(path) = &a.annotate {
            self.read(path, "the findings to annotate");
        }
        if let Some(path) = &a.lyp {
            self.read(path, "the layer properties file");
        }
        if let (Some(list), Some(out)) = (&a.views, &a.out) {
            self.read(list, "the list of views");
            let Ok(views) = ViewList::read(list) else {
                return;
            };
            let digits = views.entries.len().to_string().len().max(2);
            for (i, e) in views.entries.iter().enumerate() {
                self.view_layouts(&e.view, None, g);
                self.write(
                    &out.join(picture_name(i + 1, digits, &e.name)),
                    "a picture of --views",
                    Kind::Picture,
                );
            }
            self.write(
                &out.join(PICTURES_RECORD),
                "the record of --out",
                Kind::PictureRecord,
            );
            return;
        }
        if let Some(path) = &a.view {
            self.read(path, "the view");
            if let Ok(view) = View::read(path) {
                self.view_layouts(&view, a.file.as_deref(), g);
            }
        } else if let Some(file) = &a.file {
            self.layout(file, "the layout", index_for(g, file).ok().flatten(), true);
        }
        self.write_opt(a.png.as_deref(), "--png", Kind::Picture);
    }

    /// The layouts a view names, and their indexes, as `render` opens them: `file` in place of
    /// the first when it is given.
    fn view_layouts(&mut self, view: &View, file: Option<&Path>, g: &Global) {
        let first = file.map_or_else(|| PathBuf::from(&view.path), Path::to_path_buf);
        let index = index_for(g, &first).ok().flatten();
        self.layout(&first, "the layout", index, true);
        if let Some(against) = &view.against {
            let second = PathBuf::from(&against.path);
            let index = in_index_dir(g, &second).ok().flatten();
            self.layout(&second, "the second layout", index, true);
        }
    }

    /// A layout and its index ([`index_files`]): the one named for it, which the command writes
    /// when it `builds`, else the ones beside the layout and in the cache that it reads. Opening
    /// an index writes the record of its last check beside it, and building one makes its lock.
    fn layout(&mut self, file: &Path, what: &str, named: Option<PathBuf>, builds: bool) {
        self.read(file, what);
        let of = format!("the index of {}", full_path(file));
        let index = index_files(file, named.as_deref());
        match index.named {
            Some(p) if builds => self.writes.push((p, of.clone(), Some(Kind::Index))),
            Some(p) => self.reads.push((p, of.clone())),
            None => {
                for p in index.defaults {
                    self.reads.push((p, of.clone()));
                }
            }
        }
        for p in index.locks {
            self.writes.push((p, format!("the lock of {of}"), None));
        }
        for p in index.records {
            let record = format!("the record of the last check of {of}");
            self.writes.push((p, record, Some(Kind::Verified)));
        }
    }

    fn read(&mut self, path: &Path, what: &str) {
        self.reads.push((path.to_path_buf(), what.to_string()));
    }

    /// Adds a file the call writes as `kind`, named in a refusal as `what`.
    pub fn write(&mut self, path: &Path, what: &str, kind: Kind) {
        self.writes
            .push((path.to_path_buf(), what.to_string(), Some(kind)));
    }

    fn write_opt(&mut self, path: Option<&Path>, what: &str, kind: Kind) {
        if let Some(p) = path {
            self.write(p, what, kind);
        }
    }

    /// Refuses, as `invalid_argument`, a write that names a file the command reads or a file
    /// another write names, and one over a file that holds something other than what it writes.
    /// Which file each path names is asked once, so every path is compared by the file a handle
    /// on it opens and not by how it is spelt.
    pub fn check(&self) -> Result<(), CliError> {
        if let Some(dir) = &self.index_dir {
            refuse_file_as_folder(dir)
                .map_err(|why| CliError::usage(format!("--index-dir: {why}")))?;
        }
        let reads: Vec<FileId> = self.reads.iter().map(|(p, _)| FileId::of(p)).collect();
        let writes: Vec<FileId> = self.writes.iter().map(|(p, ..)| FileId::of(p)).collect();
        for (i, (path, writer, kind)) in self.writes.iter().enumerate() {
            if let Some((_, what)) = self
                .reads
                .iter()
                .zip(&reads)
                .find_map(|(r, id)| id.is(&writes[i]).then_some(r))
            {
                return Err(refused(path, what, writer));
            }
            for ((_, what, _), id) in self.writes[..i].iter().zip(&writes) {
                if what != writer && id.is(&writes[i]) {
                    let named = if what.starts_with("--") {
                        format!("where {what} writes")
                    } else {
                        what.clone()
                    };
                    return Err(refused(path, &named, writer));
                }
            }
            if let Some(kind) = kind {
                refuse_write(path, *kind, self.overwrite)
                    .map_err(|why| CliError::usage(format!("{writer}: {why}")))?;
            }
        }
        Ok(())
    }
}

fn refused(path: &Path, what: &str, writer: &str) -> CliError {
    CliError::usage(format!(
        "{} is {what}, and {writer} would overwrite it; give {writer} another path",
        path.display()
    ))
}

/// Refuses a folder that is a file, or is in one: the first of `dir` and the folders above it
/// that is there must be a folder, or no index can be made in it.
fn refuse_file_as_folder(dir: &Path) -> Result<(), String> {
    match dir
        .ancestors()
        .find(|p| !p.as_os_str().is_empty() && p.exists())
    {
        Some(there) if !there.is_dir() => Err(format!(
            "{} is a file, not a folder; give a folder to keep indexes in",
            there.display()
        )),
        _ => Ok(()),
    }
}

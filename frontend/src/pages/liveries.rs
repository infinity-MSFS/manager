// Copyright (c) 2026 Infinity Simulations LLC.
// SPDX-License-Identifier: MIT

use infinity_ipc::catalog::{Livery, LiveryCatalog, ProductId};
use infinity_ipc::commands as cmd;
use infinity_ipc::dto::{Channel, InstallRequest, InstalledPackage, LiveryView, livery_job_id};
use infinity_ipc::{IpcError, IpcResult};
use infinity_ui::icons::IconData;
use infinity_ui::prelude::*;
use leptos_router::hooks::use_params_map;

use super::install::InstallControls;
use super::{ErrorNote, Page};
use crate::editorial::{EYEBROW, HoverRule, PageHead, SectionLabel};
use crate::ipc;
use crate::routes;
use crate::state::{AppState, use_app};

const TWO: IconData =
    IconData::new(r#"<rect width="18" height="18" x="3" y="3" rx="2"/><path d="M12 3v18"/>"#);
const FOUR: IconData = IconData::new(
    r#"<rect width="18" height="18" x="3" y="3" rx="2"/><path d="M7.5 3v18"/><path d="M12 3v18"/><path d="M16.5 3v18"/>"#,
);
const LIST: IconData = IconData::new(
    r#"<path d="M3 6h.01"/><path d="M3 12h.01"/><path d="M3 18h.01"/><path d="M8 6h13"/><path d="M8 12h13"/><path d="M8 18h13"/>"#,
);

/// Which liveries the page lists, by whether they are installed.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Show {
    #[default]
    All,
    Installed,
    NotInstalled,
}

impl Show {
    /// What the heading counts.
    fn heading(self, count: usize) -> &'static str {
        match self {
            Self::All if count == 1 => "livery",
            Self::All => "liveries",
            Self::Installed => "installed",
            Self::NotInstalled => "not installed",
        }
    }

    fn nothing(self) -> &'static str {
        match self {
            Self::All => "No liveries match.",
            Self::Installed => "No installed liveries match.",
            Self::NotInstalled => "Every matching livery is installed.",
        }
    }
}

/// An aircraft's published liveries, each installable like a product.
/// Liveries only for variants the account does not own are left out.
#[component]
pub(crate) fn Liveries() -> impl IntoView {
    let app = use_app();
    let params = use_params_map();
    let product = Memo::new(move |_| params.with(|p| p.get("product").unwrap_or_default()));
    let catalog = LocalResource::new(move || {
        let product = product.get();
        async move { ipc::invoke::<cmd::CatalogLiveries>(&product).await }
    });
    let filter = RwSignal::new(String::new());
    let show = RwSignal::new(Show::default());
    let channel = app.channel();
    let layout = Memo::new(move |_| app.prefs.with(|p| p.livery_view));
    let owned = Memo::new(move |_| {
        app.entitlements
            .with(|e| e.as_ref().map(|e| e.products.clone()).unwrap_or_default())
    });

    view! {
        <Page>
            <PageHead eyebrow="Infinity / Liveries" title="Livery" accent="Manager." />
            <div class="mb-10 flex flex-wrap items-center gap-4">
                <Button variant=Variant::Ghost href=routes::LIBRARY icon=icons::ARROW_LEFT>
                    "Library"
                </Button>
                <div class="max-w-sm min-w-56 flex-1">
                    <TextInput
                        value=filter
                        on_input=Callback::new(move |v| filter.set(v))
                        placeholder="Filter by name, creator, tag or aircraft"
                        icon=icons::SEARCH
                    />
                </div>
                <div class="ml-auto flex flex-wrap items-center gap-6">
                    <UpdateAll catalog=catalog owned=owned />
                    <ShowPicker show=show />
                    <ViewPicker app=app current=layout />
                </div>
            </div>
            <Suspense fallback=|| view! { <Skeleton class="h-64 w-full" /> }>
                {move || {
                    catalog
                        .get()
                        .map(|result| match result {
                            Ok(catalog) => {
                                let needle = filter.get().to_lowercase();
                                let owned = owned.get();
                                let show = show.get();
                                let aircraft = catalog.product_id.clone();
                                // Read only when it filters, so an install finishing
                                // under All does not redraw every card.
                                let installed: Vec<String> = match show {
                                    Show::All => Vec::new(),
                                    _ => app.installed.with(|all| all.iter().map(|p| p.product_id.clone()).collect()),
                                };
                                let wanted = |l: &Livery| match show {
                                    Show::All => true,
                                    Show::Installed => installed.contains(&livery_job_id(&aircraft, &l.id)),
                                    Show::NotInstalled => !installed.contains(&livery_job_id(&aircraft, &l.id)),
                                };
                                let shown: Vec<Livery> = catalog
                                    .liveries
                                    .iter()
                                    .filter(|l| catalog.shown_to(l, &owned) && matches(l, &needle) && wanted(l))
                                    .cloned()
                                    .collect();
                                let heading = view! {
                                    <SectionLabel num=shown.len().to_string() label=show.heading(shown.len()) />
                                };
                                if shown.is_empty() {
                                    return view! {
                                        {heading}
                                        <p class="border-t border-white/10 py-10 font-light text-white/55">
                                            {show.nothing()}
                                        </p>
                                    }
                                        .into_any();
                                }
                                let channel = channel.get_untracked();
                                let layout = layout.get();
                                let items = shown
                                    .into_iter()
                                    .map(|l| match layout {
                                        LiveryView::List => {
                                            view! { <LiveryRow aircraft=aircraft.clone() livery=l channel=channel /> }
                                                .into_any()
                                        }
                                        _ => {
                                            view! {
                                                <LiveryCard
                                                    aircraft=aircraft.clone()
                                                    livery=l
                                                    channel=channel
                                                    compact=layout == LiveryView::Four
                                                />
                                            }
                                                .into_any()
                                        }
                                    })
                                    .collect_view();
                                let class = match layout {
                                    LiveryView::Two => "grid gap-10 md:grid-cols-2",
                                    LiveryView::Four => "grid gap-8 sm:grid-cols-2 xl:grid-cols-4",
                                    LiveryView::List => "flex flex-col",
                                };
                                view! {
                                    {heading}
                                    <div class=class>{items}</div>
                                }
                                    .into_any()
                            }
                            Err(error) => view! { <ErrorNote error=error /> }.into_any(),
                        })
                }}
            </Suspense>
        </Page>
    }
}

/// Job ids of the installed liveries whose version is not the catalog's:
/// the ones [`InstallControls`] offers an update or a reinstall for. Only
/// liveries shown to an account owning `owned` count.
fn outdated(
    catalog: &LiveryCatalog,
    owned: &[ProductId],
    installed: &[InstalledPackage],
) -> Vec<String> {
    catalog
        .liveries
        .iter()
        .filter(|l| catalog.shown_to(l, owned))
        .filter_map(|l| {
            let id = livery_job_id(&catalog.product_id, &l.id);
            let package = installed.iter().find(|p| p.product_id == id)?;
            (package.version.as_deref() != Some(l.version.as_str())).then_some(id)
        })
        .collect()
}

/// Updates every installed livery of the aircraft that is behind the
/// catalog, whatever the page is filtered to; each runs as its own job.
/// Hidden when none is behind.
#[component]
fn UpdateAll(
    catalog: LocalResource<IpcResult<LiveryCatalog>>,
    owned: Memo<Vec<ProductId>>,
) -> impl IntoView {
    let app = use_app();
    let error = RwSignal::new(None::<IpcError>);
    let behind = Memo::new(move |_| match catalog.get() {
        Some(Ok(catalog)) => owned.with(|owned| {
            app.installed
                .with(|installed| outdated(&catalog, owned, installed))
        }),
        _ => Vec::new(),
    });
    // A livery with a job is already updating, or was paused or failed part
    // way: its own row resumes or discards it.
    let pending = Memo::new(move |_| {
        app.jobs.with(|jobs| {
            behind.with(|ids| {
                ids.iter()
                    .filter(|id| !jobs.contains_key(*id))
                    .cloned()
                    .collect::<Vec<_>>()
            })
        })
    });
    let update_all = Action::new_local(move |ids: &Vec<String>| {
        let ids = ids.clone();
        let channel = app.channel().get_untracked();
        async move {
            error.set(None);
            for product_id in ids {
                let request = InstallRequest {
                    product_id,
                    channel,
                };
                if let Err(e) = ipc::invoke::<cmd::InstallStart>(&request).await {
                    error.set(Some(e));
                }
            }
        }
    });
    let running = update_all.pending();
    let input = update_all.input();
    let offered = Memo::new(move |_| running.get() || !pending.with(Vec::is_empty));
    // While they start, the count is of those being started, not of those left.
    let count = move || {
        input
            .with(|ids| ids.as_ref().map(Vec::len))
            .unwrap_or_else(|| pending.with(Vec::len))
    };

    view! {
        {move || error.get().map(|e| view! { <ErrorNote error=e /> })}
        {move || {
            offered
                .get()
                .then(|| {
                    view! {
                        <Button
                            variant=Variant::Solid
                            size=Size::Sm
                            icon=icons::REFRESH_CW
                            loading=running
                            on_click=Callback::new(move |()| {
                                update_all.dispatch(pending.get_untracked());
                            })
                        >
                            {move || format!("Update all ({})", count())}
                        </Button>
                    }
                })
        }}
    }
}

/// A label and its row of [`Choice`]s, one of them pressed.
#[component]
fn Segmented(id: &'static str, label: &'static str, children: Children) -> impl IntoView {
    view! {
        <div class="flex items-center gap-3">
            <span id=id class=cn!(EYEBROW, "text-white/40")>
                {label}
            </span>
            <div class="flex overflow-hidden rounded-sm border border-white/10" role="group" aria-labelledby=id>
                {children()}
            </div>
        </div>
    }
}

#[component]
fn Choice(
    #[prop(into)] selected: Signal<bool>,
    on_click: Callback<()>,
    #[prop(optional)] icon: Option<IconData>,
    label: &'static str,
) -> impl IntoView {
    view! {
        <button
            type="button"
            aria-pressed=move || selected.get().to_string()
            class=move || {
                cn!(
                    "flex h-9 items-center gap-2 px-3 text-xs transition-colors",
                    if selected.get() { "bg-white/15 text-white" } else { "text-white/50 hover:text-white/80" },
                )
            }
            on:click=move |_| on_click.run(())
        >
            {icon.map(|icon| view! { <Icon icon=icon class="h-4 w-4" /> })}
            {label}
        </button>
    }
}

/// Show: every livery, or only those installed or not. Not remembered.
#[component]
fn ShowPicker(show: RwSignal<Show>) -> impl IntoView {
    let choice = move |value: Show, label: &'static str| {
        view! {
            <Choice
                selected=Signal::derive(move || show.get() == value)
                on_click=Callback::new(move |()| show.set(value))
                label=label
            />
        }
    };
    view! {
        <Segmented id="livery-show" label="Show">
            {choice(Show::All, "All")}
            {choice(Show::Installed, "Installed")}
            {choice(Show::NotInstalled, "Not installed")}
        </Segmented>
    }
}

/// View by: two per row, four per row, or a list; remembered in preferences.
#[component]
fn ViewPicker(app: AppState, current: Memo<LiveryView>) -> impl IntoView {
    let error = RwSignal::new(None);
    let pick = move |view: LiveryView| {
        let mut prefs = app.prefs.get_untracked();
        if prefs.livery_view == view {
            return;
        }
        prefs.livery_view = view;
        app.prefs.set(prefs.clone());
        leptos::task::spawn_local(async move {
            error.set(ipc::invoke::<cmd::PrefsSave>(&prefs).await.err());
        });
    };
    let choice = move |view: LiveryView, icon: IconData, label: &'static str| {
        view! {
            <Choice
                selected=Signal::derive(move || current.get() == view)
                on_click=Callback::new(move |()| pick(view))
                icon=icon
                label=label
            />
        }
    };
    view! {
        {move || error.get().map(|e| view! { <ErrorNote error=e /> })}
        <Segmented id="livery-view-by" label="View by">
            {choice(LiveryView::Two, TWO, "2 per row")}
            {choice(LiveryView::Four, FOUR, "4 per row")}
            {choice(LiveryView::List, LIST, "List")}
        </Segmented>
    }
}

fn matches(livery: &Livery, needle: &str) -> bool {
    needle.is_empty()
        || [&livery.name, &livery.creator]
            .into_iter()
            .chain(&livery.tags)
            .chain(&livery.contents)
            .any(|s| s.to_lowercase().contains(needle))
}

/// The aircraft a livery package holds, one a line.
#[component]
fn Contents(contents: Vec<String>, #[prop(optional)] compact: bool) -> impl IntoView {
    (!contents.is_empty()).then(|| {
        view! {
            <div class="mt-3">
                <p class=cn!("mb-1", EYEBROW, "text-white/40")>"Contents"</p>
                <ul class=cn!(
                    "flex flex-col gap-0.5 font-light text-white/70",
                    if compact { "text-xs" } else { "text-sm" },
                )>
                    {contents.into_iter().map(|c| view! { <li>{c}</li> }).collect_view()}
                </ul>
            </div>
        }
    })
}

#[component]
fn Tags(tags: Vec<String>) -> impl IntoView {
    (!tags.is_empty()).then(|| {
        view! {
            <div class="mt-3 flex flex-wrap gap-1.5">
                {tags.into_iter().map(|t| view! { <Badge>{t}</Badge> }).collect_view()}
            </div>
        }
    })
}

#[component]
fn LiveryCard(aircraft: String, livery: Livery, channel: Channel, compact: bool) -> impl IntoView {
    let gallery = if livery.gallery_urls.is_empty() {
        vec![livery.preview_url.clone()]
    } else {
        livery.gallery_urls.clone()
    };
    let count = gallery.len();
    let shown = RwSignal::new(0usize);
    let gallery = StoredValue::new(gallery);
    let step = move |delta: usize| {
        Callback::new(move |()| shown.update(|i| *i = (*i + delta) % count.max(1)))
    };

    view! {
        <article class=cn!("group relative flex flex-col border-t border-white/10", if compact { "pt-4" } else { "pt-6" })>
            <HoverRule />
            <div class=cn!(
                "relative aspect-video overflow-hidden rounded-sm border border-white/10 bg-white/5",
                if compact { "mb-3" } else { "mb-5" },
            )>
                <img
                    src=move || gallery.with_value(|g| g.get(shown.get()).cloned().unwrap_or_default())
                    alt=livery.name.clone()
                    class="h-full w-full object-cover"
                />
                {(count > 1)
                    .then(|| {
                        view! {
                            <div class="absolute right-2 bottom-2 flex gap-1">
                                <Button variant=Variant::Glass size=Size::Sm icon=icons::CHEVRON_LEFT on_click=step(count - 1)>
                                    ""
                                </Button>
                                <Button variant=Variant::Glass size=Size::Sm icon=icons::CHEVRON_RIGHT on_click=step(1)>
                                    ""
                                </Button>
                            </div>
                        }
                    })}
            </div>
            <p class=cn!("mb-2", EYEBROW)>{format!("{} · v{}", livery.creator, livery.version)}</p>
            <h2 class=cn!("font-medium tracking-tight", if compact { "text-base" } else { "text-xl" })>{livery.name.clone()}</h2>
            <p class=cn!(
                "mt-2 font-light text-white/65",
                if compact { "line-clamp-2 text-xs" } else { "line-clamp-3 text-sm" },
            )>{livery.description.clone()}</p>
            <Contents contents=livery.contents.clone() compact=compact />
            <Tags tags=livery.tags.clone() />
            <InstallControls
                id=livery_job_id(&aircraft, &livery.id)
                name=livery.name.clone()
                latest=livery.version.clone()
                channel=channel
            />
        </article>
    }
}

/// One livery a line: its picture, what it is, and its install button.
#[component]
fn LiveryRow(aircraft: String, livery: Livery, channel: Channel) -> impl IntoView {
    view! {
        <article class="group relative grid gap-6 border-t border-white/10 py-5 md:grid-cols-[12rem_1fr_18rem]">
            <HoverRule />
            <div class="aspect-video overflow-hidden rounded-sm border border-white/10 bg-white/5">
                <img src=livery.preview_url.clone() alt=livery.name.clone() class="h-full w-full object-cover" />
            </div>
            <div class="min-w-0">
                <p class=cn!("mb-1", EYEBROW)>{format!("{} · v{}", livery.creator, livery.version)}</p>
                <h2 class="text-lg font-medium tracking-tight">{livery.name.clone()}</h2>
                <p class="mt-1 line-clamp-2 text-sm font-light text-white/65">{livery.description.clone()}</p>
                <Contents contents=livery.contents.clone() compact=true />
                <Tags tags=livery.tags.clone() />
            </div>
            <div class="[&>div]:mt-0">
                <InstallControls
                    id=livery_job_id(&aircraft, &livery.id)
                    name=livery.name.clone()
                    latest=livery.version.clone()
                    channel=channel
                />
            </div>
        </article>
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const AIRCRAFT: &str = "aerodynamics-t38c";

    fn livery(id: &str, version: &str, tags: &[&str]) -> Livery {
        Livery {
            id: id.to_owned(),
            name: id.to_owned(),
            creator: String::new(),
            version: version.to_owned(),
            description: String::new(),
            tags: tags.iter().map(|t| (*t).to_owned()).collect(),
            contents: Vec::new(),
            archive_url: String::new(),
            archive_key: String::new(),
            preview_url: String::new(),
            gallery_urls: Vec::new(),
            package_dir_name: id.to_owned(),
            depot: None,
        }
    }

    fn installed(livery: &str, version: Option<&str>) -> InstalledPackage {
        InstalledPackage {
            product_id: livery_job_id(AIRCRAFT, livery),
            version: version.map(str::to_owned),
            path: String::new(),
            package_dir_name: livery.to_owned(),
            installed_at: None,
        }
    }

    fn catalog(liveries: Vec<Livery>) -> LiveryCatalog {
        LiveryCatalog {
            schema_version: 1,
            product_id: AIRCRAFT.to_owned(),
            shared_folder: None,
            tag_requires: [("Premium".to_owned(), "t38c-premium".to_owned())].into(),
            liveries,
            expires_at: String::new(),
        }
    }

    #[test]
    fn outdated_is_the_installed_liveries_behind_the_catalog() {
        let catalog = catalog(vec![
            livery("current", "1.2.0", &[]),
            livery("behind", "1.2.0", &[]),
            livery("unknown", "1.2.0", &[]),
            livery("absent", "1.2.0", &[]),
        ]);
        let installed = [
            installed("current", Some("1.2.0")),
            installed("behind", Some("1.1.0")),
            installed("unknown", None),
            // Another aircraft's, and the aircraft itself.
            InstalledPackage {
                product_id: livery_job_id("other", "absent"),
                ..installed("absent", Some("1.0.0"))
            },
            InstalledPackage {
                product_id: AIRCRAFT.to_owned(),
                ..installed("absent", Some("1.0.0"))
            },
        ];
        assert_eq!(
            outdated(&catalog, &[], &installed),
            [
                livery_job_id(AIRCRAFT, "behind"),
                livery_job_id(AIRCRAFT, "unknown")
            ]
        );
    }

    #[test]
    fn outdated_leaves_out_liveries_the_account_is_not_shown() {
        let catalog = catalog(vec![livery("gated", "2.0.0", &["premium"])]);
        let installed = [installed("gated", Some("1.0.0"))];
        assert!(outdated(&catalog, &[], &installed).is_empty());
        assert_eq!(
            outdated(&catalog, &["t38c-premium".to_owned()], &installed),
            [livery_job_id(AIRCRAFT, "gated")]
        );
    }
}

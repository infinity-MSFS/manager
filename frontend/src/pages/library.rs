// Copyright (c) 2026 Infinity Simulations LLC.
// SPDX-License-Identifier: MIT

use infinity_ipc::IpcErrorCode;
use infinity_ipc::catalog::{ChangelogEntry, OwnershipPolicy, Product, ProductId};
use infinity_ipc::commands as cmd;
use infinity_ipc::dto::{ChangelogRequest, Channel};
use infinity_ui::prelude::*;
use leptos_router::hooks::use_navigate;
use wasm_bindgen::JsCast;

use super::install::{InstallControls, human_bytes};
use super::{ErrorNote, Page};
use crate::editorial::{EYEBROW, HeaderStat, HoverRule, PageHead};
use crate::ext::use_extensions;
use crate::ipc;
use crate::markdown::Markdown;
use crate::navdata::{NavdataNotice, installed_cycle, use_navdata};
use crate::routes;
use crate::state::use_app;

#[component]
pub(crate) fn Library() -> impl IntoView {
    let app = use_app();
    let channel = app.channel();
    let catalog = LocalResource::new(move || {
        let channel = channel.get();
        async move { ipc::invoke::<cmd::CatalogFetch>(&channel).await }
    });
    // Picks up packages added or removed outside the manager. The result
    // also arrives as `InstalledChanged`; only a failure needs showing here.
    let rescan = LocalResource::new(move || {
        let channel = channel.get();
        async move { ipc::invoke::<cmd::InstalledRescan>(&channel).await }
    });
    let lists_product = use_extensions().lists_product;
    let visible = Signal::derive(move || match catalog.get() {
        Some(Ok(c)) => Some(Ok(c
            .products
            .into_iter()
            .filter(|p| app.shows(p) && lists_product.is_none_or(|lists| lists(app, p)))
            .collect::<Vec<_>>())),
        Some(Err(e)) => Some(Err(e)),
        None => None,
    });
    let count = Signal::derive(move || match visible.get() {
        Some(Ok(p)) => format!("{:02}", p.len()),
        _ => "—".to_owned(),
    });
    let channel_label = Signal::derive(move || title_case(channel.get()));
    // A memo, so only a change to the order itself redraws the rows.
    let saved_order = Memo::new(move |_| app.prefs.with(|p| p.library_order.clone()));
    let arranging = RwSignal::new(false);
    let can_arrange = Signal::derive(move || {
        !arranging.get() && matches!(visible.get(), Some(Ok(p)) if p.len() > 1)
    });

    view! {
        <Page>
            <PageHead
                eyebrow="Infinity / Library"
                title="My"
                accent="Library."
                lead="Manage your installed products and downloads."
                aside=ViewFn::from(move || {
                    view! {
                        <dl class="flex gap-10 font-mono text-[11px] md:flex-col md:gap-4 md:text-right">
                            <HeaderStat label="Products" value=count />
                            <HeaderStat label="Channel" value=channel_label />
                        </dl>
                    }
                })
            />
            {move || {
                rescan
                    .get()
                    .and_then(Result::err)
                    .filter(|e| e.code != IpcErrorCode::Unsupported)
                    .map(|e| view! { <div class="mb-10"><ErrorNote error=e /></div> })
            }}
            <div class="mb-8 flex items-center gap-4">
                <div class=cn!("flex flex-1 items-center gap-4", EYEBROW)>
                    <span class="text-accent-400/80">"01"</span>
                    <span>"Products"</span>
                    <span class="h-px flex-1 bg-white/10"></span>
                </div>
                {move || {
                    can_arrange
                        .get()
                        .then(|| {
                            view! {
                                <Button
                                    variant=Variant::Ghost
                                    size=Size::Sm
                                    icon=GRIP
                                    on_click=Callback::new(move |()| arranging.set(true))
                                >
                                    "Reorder"
                                </Button>
                            }
                        })
                }}
            </div>
            <Suspense fallback=|| view! { <RowsSkeleton /> }>
                {move || {
                    visible
                        .get()
                        .map(|result| match result {
                            Ok(products) if products.is_empty() => {
                                view! { <Empty /> }.into_any()
                            }
                            Ok(products) if arranging.get() => {
                                let catalog_order = products.iter().map(|p| p.id.clone()).collect();
                                let products = in_saved_order(products, &saved_order.get_untracked());
                                view! { <Arrange products=products catalog_order=catalog_order open=arranging /> }
                                    .into_any()
                            }
                            Ok(products) => {
                                let products = in_saved_order(products, &saved_order.get());
                                view! {
                                    <div class="flex flex-col gap-10">
                                        {products
                                            .into_iter()
                                            .enumerate()
                                            .map(|(i, p)| {
                                                view! { <ProductRow index=i + 1 product=p channel=channel.get_untracked() /> }
                                            })
                                            .collect_view()}
                                    </div>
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

/// Lucide's `grip-vertical`.
const GRIP: IconData = IconData::new(
    r#"<circle cx="9" cy="12" r="1"/><circle cx="9" cy="5" r="1"/><circle cx="9" cy="19" r="1"/><circle cx="15" cy="12" r="1"/><circle cx="15" cy="5" r="1"/><circle cx="15" cy="19" r="1"/>"#,
);

/// Products the saved order names come first, as it has them; the rest keep
/// catalog order behind them, so a new product lands at the end.
fn in_saved_order(mut products: Vec<Product>, order: &[ProductId]) -> Vec<Product> {
    products.sort_by_key(|p| {
        order
            .iter()
            .position(|id| *id == p.id)
            .unwrap_or(usize::MAX)
    });
    products
}

/// What to save for an arrangement. Catalog order saves as nothing, so the
/// library goes back to following the catalog. Ids the old order named that
/// are not on screen (another channel, a signed-out account) keep their
/// place behind the arranged ones.
fn order_to_save(
    arranged: Vec<ProductId>,
    catalog: &[ProductId],
    previous: &[ProductId],
) -> Vec<ProductId> {
    if arranged == catalog {
        return Vec::new();
    }
    let hidden: Vec<ProductId> = previous
        .iter()
        .filter(|id| !arranged.contains(id))
        .cloned()
        .collect();
    arranged.into_iter().chain(hidden).collect()
}

/// Height of an arrange row and the gap under it, in px. Rows are a fixed
/// size so a drag is plain arithmetic, with nothing to measure.
const ROW: i32 = 64;
const STEP: i32 = ROW + 8;

/// A row being dragged: where it started and how far the pointer has gone.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Drag {
    from: i32,
    start_y: i32,
    dy: i32,
}

impl Drag {
    /// The dragged row's offset, held inside the list.
    fn offset(self, len: i32) -> i32 {
        self.dy
            .clamp(-self.from * STEP, (len - 1 - self.from).max(0) * STEP)
    }

    /// The slot the row would drop into: the nearest one.
    fn to(self, len: i32) -> i32 {
        self.from + (self.offset(len) + STEP / 2).div_euclid(STEP)
    }

    /// How many slots row `i` steps aside to make room: -1, 0 or 1.
    fn shift(self, i: i32, len: i32) -> i32 {
        let to = self.to(len);
        if self.from < i && i <= to {
            -1
        } else if to <= i && i < self.from {
            1
        } else {
            0
        }
    }
}

fn move_item<T>(items: &mut Vec<T>, from: i32, to: i32) {
    let (Ok(from), Ok(to)) = (usize::try_from(from), usize::try_from(to)) else {
        return;
    };
    if from != to && from < items.len() && to < items.len() {
        let item = items.remove(from);
        items.insert(to, item);
    }
}

/// The library as a compact list to drag into order. Nothing is saved until
/// Save; `open` is cleared on the way out.
#[component]
fn Arrange(
    products: Vec<Product>,
    catalog_order: Vec<ProductId>,
    open: RwSignal<bool>,
) -> impl IntoView {
    let app = use_app();
    let reduce_motion = app.reduce_motion();
    let len = i32::try_from(products.len()).unwrap_or(i32::MAX);
    let initial = StoredValue::new(products.iter().map(|p| p.id.clone()).collect::<Vec<_>>());
    let catalog_order = StoredValue::new(catalog_order);
    let items = RwSignal::new(products);
    let drag = RwSignal::new(None::<Drag>);
    let error = RwSignal::new(None);
    let saving = RwSignal::new(false);

    let ids = move || items.with(|all| all.iter().map(|p| p.id.clone()).collect::<Vec<_>>());
    let changed = Signal::derive(move || initial.with_value(|i| *i != ids()));
    let is_default = Signal::derive(move || catalog_order.with_value(|c| *c == ids()));

    let reset = move |()| {
        items.update(|all| {
            catalog_order.with_value(|order| {
                all.sort_by_key(|p| order.iter().position(|id| *id == p.id));
            });
        });
    };
    let save = move |()| {
        let mut prefs = app.prefs.get_untracked();
        prefs.library_order =
            catalog_order.with_value(|catalog| order_to_save(ids(), catalog, &prefs.library_order));
        saving.set(true);
        leptos::task::spawn_local(async move {
            match ipc::invoke::<cmd::PrefsSave>(&prefs).await {
                Ok(()) => open.set(false),
                Err(e) => {
                    saving.set(false);
                    error.set(Some(e));
                }
            }
        });
    };

    view! {
        <div>
            <div class="mb-5 flex flex-wrap items-center justify-between gap-4">
                <p class="text-sm font-light text-white/55">
                    "Drag products into the order you want, or focus one and use the arrow keys."
                </p>
                <div class="flex items-center gap-2">
                    <Button
                        variant=Variant::Ghost
                        size=Size::Sm
                        disabled=is_default
                        on_click=Callback::new(reset)
                    >
                        "Reset"
                    </Button>
                    <Button
                        variant=Variant::Ghost
                        size=Size::Sm
                        on_click=Callback::new(move |()| open.set(false))
                    >
                        "Cancel"
                    </Button>
                    <Button
                        variant=Variant::Solid
                        size=Size::Sm
                        icon=icons::CHECK
                        loading=saving
                        disabled=Signal::derive(move || !changed.get())
                        on_click=Callback::new(save)
                    >
                        "Save order"
                    </Button>
                </div>
            </div>
            {move || error.get().map(|e| view! { <div class="mb-5"><ErrorNote error=e /></div> })}
            <ol class="flex flex-col gap-2">
                <For each=move || items.get() key=|p| p.id.clone() let:product>
                    <ArrangeRow product=product items=items drag=drag len=len reduce_motion=reduce_motion />
                </For>
            </ol>
        </div>
    }
}

#[component]
fn ArrangeRow(
    product: Product,
    items: RwSignal<Vec<Product>>,
    drag: RwSignal<Option<Drag>>,
    len: i32,
    reduce_motion: Signal<bool>,
) -> impl IntoView {
    let app = use_app();
    let id = StoredValue::new(product.id.clone());
    let named = StoredValue::new(product.clone());
    let shown_name = move || named.with_value(|p| app.product_name(p));
    // The row's place in the list; it changes as rows are dropped.
    let index = Signal::derive(move || {
        items
            .with(|all| id.with_value(|id| all.iter().position(|p| p.id == *id)))
            .and_then(|i| i32::try_from(i).ok())
            .unwrap_or(0)
    });
    let dragging = Signal::derive(move || drag.get().is_some_and(|d| d.from == index.get()));
    // Where the row would sit if the drag ended now.
    let slot = Signal::derive(move || {
        let i = index.get();
        match drag.get() {
            Some(d) if d.from == i => d.to(len),
            Some(d) => i + d.shift(i, len),
            None => i,
        }
    });
    let style = move || {
        let i = index.get();
        let offset = match drag.get() {
            Some(d) if d.from == i => d.offset(len),
            Some(d) => d.shift(i, len) * STEP,
            None => 0,
        };
        format!("height:{ROW}px;transform:translate3d(0,{offset}px,0)")
    };
    let class = move || {
        cn!(
            "relative flex cursor-grab touch-none items-center gap-4 rounded-sm border px-4 select-none",
            "outline-none focus-visible:border-accent-400/60",
            if dragging.get() {
                "z-10 cursor-grabbing border-accent-400/50 bg-accent-500/15 shadow-2xl shadow-black/50"
            } else {
                "border-white/10 bg-white/[0.03] hover:border-white/20 hover:bg-white/[0.05]"
            },
            // Rows glide aside only while a drag is on: the drop itself
            // re-places them, and must not animate back from the offset.
            (drag.get().is_some() && !dragging.get() && !reduce_motion.get())
                .then_some("transition-transform duration-200 ease-out"),
        )
    };

    let on_down = move |ev: leptos::ev::PointerEvent| {
        if ev.button() != 0 || drag.get_untracked().is_some() {
            return;
        }
        // Capture, so the row keeps the pointer wherever it goes.
        if let Some(el) = ev
            .current_target()
            .and_then(|t| t.dyn_into::<web_sys::Element>().ok())
        {
            let _ = el.set_pointer_capture(ev.pointer_id());
        }
        drag.set(Some(Drag {
            from: index.get_untracked(),
            start_y: ev.client_y(),
            dy: 0,
        }));
    };
    let on_move = move |ev: leptos::ev::PointerEvent| {
        if dragging.get_untracked() {
            drag.update(|d| {
                if let Some(d) = d {
                    d.dy = ev.client_y() - d.start_y;
                }
            });
        }
    };
    let on_up = move |_: leptos::ev::PointerEvent| {
        if !dragging.get_untracked() {
            return;
        }
        if let Some(d) = drag.get_untracked() {
            drag.set(None);
            items.update(|all| move_item(all, d.from, d.to(len)));
        }
    };
    let on_key = move |ev: leptos::ev::KeyboardEvent| {
        let by = match ev.key().as_str() {
            "ArrowUp" => -1,
            "ArrowDown" => 1,
            _ => return,
        };
        ev.prevent_default();
        let from = index.get_untracked();
        items.update(|all| move_item(all, from, from + by));
        // Moving the row in the DOM drops its focus; hand it back.
        if let Some(el) = ev
            .current_target()
            .and_then(|t| t.dyn_into::<web_sys::HtmlElement>().ok())
        {
            request_animation_frame(move || {
                let _ = el.focus();
            });
        }
    };

    view! {
        <li
            tabindex="0"
            class=class
            style=style
            aria-label=move || format!("{}, position {} of {len}", shown_name(), slot.get() + 1)
            on:pointerdown=on_down
            on:pointermove=on_move
            on:pointerup=on_up
            on:pointercancel=on_up
            on:keydown=on_key
        >
            <Icon icon=GRIP class="h-4 w-4 text-white/30" />
            <span class="w-6 font-mono text-[11px] text-accent-400/80">
                {move || format!("{:02}", slot.get() + 1)}
            </span>
            <div class="pointer-events-none aspect-video h-10 shrink-0 overflow-hidden rounded-sm border border-white/10 bg-white/5">
                {product
                    .image_src
                    .clone()
                    .map(|src| view! { <img src=src alt="" draggable="false" class="h-full w-full object-cover" /> })}
            </div>
            <span class="min-w-0 flex-1 truncate font-medium tracking-tight">{shown_name}</span>
            <span class=cn!(EYEBROW, "hidden text-white/40 sm:block")>{product.vendor.clone()}</span>
        </li>
    }
}

#[component]
fn Empty() -> impl IntoView {
    let app = use_app();
    let hint = move || {
        if app.capabilities.get().accounts && app.entitlements.get().is_none() {
            "Sign in to see the products you own."
        } else {
            "No products on this channel yet."
        }
    };
    view! { <p class="border-t border-white/10 py-10 font-light text-white/55">{hint}</p> }
}

#[component]
fn ProductRow(index: usize, product: Product, channel: Channel) -> impl IntoView {
    let app = use_app();
    let navigate = use_navigate();
    let status = if product.coming_soon {
        "Coming soon"
    } else if matches!(product.ownership, OwnershipPolicy::Free) {
        "Free"
    } else {
        "Owned"
    };
    let installed = app.installed_package(product.id.clone());
    let id = StoredValue::new(product.id.clone());
    let airac = installed_cycle(use_navdata(), id);
    // The name the account sees, followed live (`AppState::product_name`).
    let named = StoredValue::new(product.clone());
    let shown_name = move || named.with_value(|p| app.product_name(p));
    // Re-measured whenever the installed version changes.
    let size = LocalResource::new(move || {
        let version = installed.get().map(|p| p.version);
        async move {
            match version {
                Some(_) => ipc::invoke::<cmd::InstalledSize>(&id.get_value())
                    .await
                    .ok()
                    .flatten(),
                None => None,
            }
        }
    });
    let changelog = LocalResource::new(move || async move {
        let request = ChangelogRequest {
            product_id: id.get_value(),
            channel,
        };
        ipc::invoke::<cmd::CatalogChangelog>(&request)
            .await
            .unwrap_or_default()
    });
    let configure = (crate::configurator::has_configurator(&product)).then(|| {
        let go = navigate.clone();
        let is_installed = Signal::derive(move || installed.get().is_some());
        move || {
            let go = go.clone();
            is_installed.get().then(|| {
                view! {
                    <Button
                        variant=Variant::Glass
                        size=Size::Sm
                        icon=icons::SETTINGS
                        on_click=Callback::new(move |()| go(&routes::configure(&id.get_value()), Default::default()))
                    >
                        "Configure"
                    </Button>
                }
            })
        }
    });
    let liveries = product.has_liveries.then(|| {
        let go = navigate.clone();
        view! {
            <Button
                variant=Variant::Glass
                size=Size::Sm
                icon=icons::LAYERS
                on_click=Callback::new(move |()| go(&routes::liveries(&id.get_value()), Default::default()))
            >
                "Liveries"
            </Button>
        }
    });

    // An edition's own buttons (`Extensions::product_actions`), once the
    // product is installed, as Configure is.
    let actions = {
        let extensions = crate::ext::use_extensions();
        let product = StoredValue::new(product.clone());
        let go = navigate.clone();
        move || {
            if installed.get().is_none() {
                return Vec::new();
            }
            extensions
                .product_actions
                .iter()
                .filter(|a| product.with_value(|p| (a.applies)(p)) && app.allows(a.gate))
                .map(|a| {
                    let go = go.clone();
                    let href = crate::ext::path(a.slug);
                    let (label, icon) = (a.label, a.icon);
                    view! {
                        <Button
                            variant=Variant::Glass
                            size=Size::Sm
                            icon=icon
                            on_click=Callback::new(move |()| go(&href, Default::default()))
                        >
                            {label}
                        </Button>
                    }
                })
                .collect::<Vec<_>>()
        }
    };

    view! {
        <article class="group relative grid gap-8 border-t border-white/10 pt-6 md:grid-cols-[300px_1fr]">
            <HoverRule />
            <div class="relative aspect-video overflow-hidden rounded-sm border border-white/10 bg-white/5">
                {match product.image_src.clone() {
                    Some(src) => {
                        view! {
                            <img
                                src=src
                                alt=shown_name
                                class="h-full w-full object-cover transition-transform duration-700 group-hover:scale-[1.03]"
                            />
                        }
                            .into_any()
                    }
                    None => {
                        view! {
                            <div class="flex h-full w-full items-center justify-center text-white/25">
                                <Icon icon=icons::PACKAGE class="h-10 w-10" />
                            </div>
                        }
                            .into_any()
                    }
                }}
            </div>
            <div class="flex min-w-0 flex-col">
                <div class="mb-3 flex items-center justify-between font-mono text-[11px]">
                    <span class="text-accent-400/80">{format!("{index:02}")}</span>
                    <span class=cn!(EYEBROW, "text-white/60")>{status}</span>
                </div>
                <h2 class="text-2xl font-medium tracking-tight">{shown_name}</h2>
                <p class="mt-1 mb-4 text-sm font-light text-white/45">
                    {format!("{} · v{}", product.vendor, product.version)}
                    {move || size.get().flatten().map(|b| format!(" · {} on disk", human_bytes(b)))}
                    {airac}
                </p>
                {product
                    .description
                    .clone()
                    .map(|d| {
                        view! {
                            <p class="line-clamp-2 max-w-3xl text-sm leading-relaxed font-light text-white/65">
                                {d}
                            </p>
                        }
                    })}
                <InstallControls
                    id=product.id.clone()
                    name=app.product_name(&product)
                    latest=product.version.clone()
                    channel=channel
                    coming_soon=product.coming_soon
                />
                <NavdataNotice product_id=product.id.clone() />
                <div class="mt-4 flex flex-wrap gap-2">{configure}{liveries}{actions}</div>
                {move || {
                    changelog
                        .get()
                        .filter(|c| !c.is_empty())
                        .map(|entries| view! { <ReleaseNotes entries=entries /> })
                }}
            </div>
        </article>
    }
}

/// The newest entry open, older ones behind a toggle.
#[component]
fn ReleaseNotes(entries: Vec<ChangelogEntry>) -> impl IntoView {
    let expanded = RwSignal::new(false);
    let older = entries.len().saturating_sub(1);
    let entries = StoredValue::new(entries);
    view! {
        <div class="mt-6 max-w-3xl border-l border-white/10 pl-5">
            <p class=cn!("mb-3", EYEBROW)>"Release notes"</p>
            {move || {
                let shown = if expanded.get() { usize::MAX } else { 1 };
                entries
                    .get_value()
                    .into_iter()
                    .take(shown)
                    .map(|e| view! { <Markdown text=e.changelog /> })
                    .collect_view()
            }}
            {(older > 0)
                .then(|| {
                    view! {
                        <Button
                            variant=Variant::Link
                            on_click=Callback::new(move |()| expanded.update(|e| *e = !*e))
                        >
                            {move || {
                                if expanded.get() {
                                    "Show less".to_owned()
                                } else {
                                    format!("{older} earlier versions")
                                }
                            }}
                        </Button>
                    }
                })}
        </div>
    }
}

pub(crate) fn title_case(channel: Channel) -> String {
    let s = channel.as_str();
    s.get(..1).map(str::to_uppercase).unwrap_or_default() + s.get(1..).unwrap_or_default()
}

#[component]
fn RowsSkeleton() -> impl IntoView {
    view! {
        <div class="flex flex-col gap-10">
            {(0..3)
                .map(|_| {
                    view! {
                        <div class="grid gap-8 border-t border-white/10 pt-6 md:grid-cols-[300px_1fr]">
                            <Skeleton class="aspect-video w-full rounded-sm" />
                            <div class="flex flex-col gap-3">
                                <Skeleton class="h-3 w-12" />
                                <Skeleton class="h-7 w-72" />
                                <Skeleton class="h-4 w-48" />
                                <Skeleton class="h-4 w-full max-w-xl" />
                            </div>
                        </div>
                    }
                })
                .collect_view()}
        </div>
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ids(list: &[&str]) -> Vec<ProductId> {
        list.iter().map(|s| (*s).to_owned()).collect()
    }

    #[test]
    fn nearest_slot_wins_and_stays_in_the_list() {
        let drag = |from, dy| Drag {
            from,
            start_y: 0,
            dy,
        };
        assert_eq!(drag(1, 0).to(4), 1);
        assert_eq!(drag(1, STEP / 2 - 1).to(4), 1);
        assert_eq!(drag(1, STEP / 2).to(4), 2);
        assert_eq!(drag(1, -STEP).to(4), 0);
        assert_eq!(drag(1, -9 * STEP).to(4), 0);
        assert_eq!(drag(1, 9 * STEP).to(4), 3);
        assert_eq!(drag(1, 9 * STEP).offset(4), 2 * STEP);
    }

    #[test]
    fn rows_between_step_aside() {
        let down = Drag {
            from: 0,
            start_y: 0,
            dy: 2 * STEP,
        };
        assert_eq!([1, 2, 3].map(|i| down.shift(i, 4)), [-1, -1, 0]);
        let up = Drag {
            from: 3,
            start_y: 0,
            dy: -2 * STEP,
        };
        assert_eq!([0, 1, 2].map(|i| up.shift(i, 4)), [0, 1, 1]);
    }

    #[test]
    fn move_item_reorders_and_ignores_out_of_range() {
        let mut v = vec!['a', 'b', 'c', 'd'];
        move_item(&mut v, 0, 2);
        assert_eq!(v, ['b', 'c', 'a', 'd']);
        move_item(&mut v, 3, 4);
        move_item(&mut v, 0, -1);
        assert_eq!(v, ['b', 'c', 'a', 'd']);
    }

    #[test]
    fn saved_order_is_empty_for_catalog_order_and_keeps_hidden_ids() {
        let catalog = ids(&["a", "b", "c"]);
        assert!(order_to_save(ids(&["a", "b", "c"]), &catalog, &ids(&["c", "a"])).is_empty());
        assert_eq!(
            order_to_save(ids(&["c", "a", "b"]), &catalog, &ids(&["x", "a", "y"])),
            ids(&["c", "a", "b", "x", "y"]),
        );
    }
}

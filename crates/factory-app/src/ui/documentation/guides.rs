//! The manual with installed module guides. Settings › Modules rescans packages on install,
//! update and removal, so reading its package list keeps contents and search current.
//! Guides come from the packages' Markdown files. No module is started to show them.
use std::{cell::RefCell, rc::Rc};

use factory_manual::Catalog;
use factory_modules::packages::{Package, manual_catalog};

type Key = Vec<(Package, u64)>;

thread_local! {
    static CACHE: RefCell<Option<(Key, Rc<Catalog>)>> = const { RefCell::new(None) };
}

/// Tracks the installed packages. Reads Markdown again only when a package changes.
pub(super) fn catalog() -> Rc<Catalog> {
    factory_store::with_module_packages(|packages| {
        CACHE.with(|cache| {
            let mut cache = cache.borrow_mut();
            let guides = packages
                .iter()
                .filter(|s| s.package.manifest().contributions.manual.is_some())
                .map(|s| (&s.package, s.revision));
            if let Some((current, catalog)) = &*cache
                && guides.clone().eq(current.iter().map(|(p, rev)| (p, *rev)))
            {
                return catalog.clone();
            }
            let key: Key = guides.map(|(p, rev)| (p.clone(), rev)).collect();
            let catalog = Rc::new(build(key.iter().map(|(p, _)| p)));
            *cache = Some((key, catalog.clone()));
            catalog
        })
    })
}

fn build<'a>(packages: impl Iterator<Item = &'a Package>) -> Catalog {
    let catalog = manual_catalog(packages);
    for problem in catalog.problems() {
        log::warn!(
            target: "bruk::manual",
            "module_guide.unavailable module={} reason={}",
            problem.module,
            problem.reason
        );
    }
    catalog
}

/// Says which module added a guide page, for the reader and search results.
pub(super) fn source(page: &factory_manual::Page) -> Option<String> {
    page.module
        .as_ref()
        .map(|m| format!("From the {} module", m.name))
}

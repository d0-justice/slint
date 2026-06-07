// Copyright © SixtyFPS GmbH <info@slint.dev>
// SPDX-License-Identifier: GPL-3.0-only OR LicenseRef-Slint-Royalty-free-2.0 OR LicenseRef-Slint-Software-3.0

// cspell:ignore Noto fontconfig

use femtovg::TextContext;
use i_slint_common::sharedfontique::HashedBlob;
use i_slint_core::textlayout::sharedparley::parley;
use std::cell::RefCell;
use std::collections::HashMap;

pub struct FontCache {
    pub(crate) text_context: femtovg::TextContext,
    fonts: HashMap<(HashedBlob, u32), femtovg::FontId>,
    lookup_count: u64,
    insert_count: u64,
}

impl Default for FontCache {
    fn default() -> Self {
        let text_context = TextContext::default();
        Self { text_context, fonts: Default::default(), lookup_count: 0, insert_count: 0 }
    }
}

#[derive(Clone, Copy, Default)]
pub(crate) struct FontCacheStats {
    pub lookup_count: u64,
    pub insert_count: u64,
    pub cached_font_count: usize,
    pub text_context_observed: bool,
}

impl FontCache {
    pub fn font(&mut self, font: &parley::FontData) -> femtovg::FontId {
        self.lookup_count = self.lookup_count.saturating_add(1);
        let key = (font.data.clone().into(), font.index);
        if let Some(font_id) = self.fonts.get(&key) {
            return *font_id;
        }

        let text_context = self.text_context.clone();
        let font_id =
            text_context.add_shared_font_with_index(font.data.clone(), font.index).unwrap();
        self.fonts.insert(key, font_id);
        self.insert_count = self.insert_count.saturating_add(1);
        font_id
    }

    pub(crate) fn stats(&self) -> FontCacheStats {
        FontCacheStats {
            lookup_count: self.lookup_count,
            insert_count: self.insert_count,
            cached_font_count: self.fonts.len(),
            text_context_observed: true,
        }
    }
}

thread_local! {
    pub static FONT_CACHE: RefCell<FontCache> = RefCell::new(Default::default())
}

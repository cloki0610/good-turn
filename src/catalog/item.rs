use sqlx::{FromRow, PgPool};

/// The fixed list of conditions, best first.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Condition {
    New,
    LikeNew,
    Good,
    Fair,
    ForParts,
}

impl Condition {
    pub const ALL: [Self; 5] = [Self::New, Self::LikeNew, Self::Good, Self::Fair, Self::ForParts];

    pub fn code(self) -> &'static str {
        match self {
            Self::New => "new",
            Self::LikeNew => "like-new",
            Self::Good => "good",
            Self::Fair => "fair",
            Self::ForParts => "for-parts",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::New => "New or never used",
            Self::LikeNew => "Used, like new",
            Self::Good => "Used, good",
            Self::Fair => "Used, fair",
            Self::ForParts => "For parts or repair",
        }
    }

    pub fn from_code(code: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|c| c.code() == code)
    }
}

/// The public facts about an item. Columns are listed by name, so a private
/// column added to the table later stays private until someone adds it here.
#[derive(Clone, Debug, FromRow)]
pub struct Item {
    pub public_id: String,
    pub store_slug: String,
    pub store_name: String,
    pub category_slug: String,
    pub category_name: String,
    pub status: String,
    pub title: String,
    pub description: String,
    pub price_minor: i64,
    /// `None` means the store has not set it. It never means free.
    pub postage_minor: Option<i64>,
    condition: Option<String>,
    pub size: Option<String>,
    pub measurements: Option<String>,
    pub faults: Vec<String>,
    pub unknowns: Vec<String>,
    pub photo: Option<String>,
}

pub(super) const COLUMNS: &str = "i.public_id, i.store_slug, s.name AS store_name, \
    i.category AS category_slug, c.name AS category_name, i.status, i.title, i.description, \
    i.price_minor, i.postage_minor, i.condition, i.size, i.measurements, i.faults, i.unknowns, i.photo";

pub(super) const TABLES: &str = " FROM items i \
    JOIN stores s ON s.slug = i.store_slug \
    JOIN categories c ON c.slug = i.category";

impl Item {
    /// `None` means nobody has graded it.
    pub fn condition(&self) -> Option<Condition> {
        self.condition.as_deref().and_then(Condition::from_code)
    }

    /// Sellers write these fields, so hidden characters are removed before anyone reads them.
    pub(super) fn cleaned(mut self) -> Self {
        for text in [&mut self.title, &mut self.description, &mut self.store_name] {
            *text = clean(text);
        }
        for text in [&mut self.size, &mut self.measurements].into_iter().flatten() {
            *text = clean(text);
        }
        for text in self.faults.iter_mut().chain(&mut self.unknowns) {
            *text = clean(text);
        }
        self
    }
}

/// Reads one item. Held and sold items are still readable, so an old link
/// explains itself. Drafts and items in stores that are not live are not.
pub async fn get(pool: &PgPool, public_id: &str) -> Result<Option<Item>, sqlx::Error> {
    if public_id.len() != 12 || !public_id.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Ok(None);
    }
    let mut query = sqlx::QueryBuilder::new("SELECT ");
    query
        .push(COLUMNS)
        .push(TABLES)
        .push(" WHERE s.status = 'live' AND i.status <> 'draft' AND i.public_id = ")
        .push_bind(public_id);
    let item: Option<Item> = query.build_query_as().fetch_optional(pool).await?;
    Ok(item.map(Item::cleaned))
}

/// Removes control characters and the invisible ones that can hide or reorder text.
fn clean(text: &str) -> String {
    text.chars()
        .filter(|&c| c == '\n' || !(c.is_control() || is_invisible(c)))
        .collect()
}

fn is_invisible(c: char) -> bool {
    matches!(c,
        '\u{00AD}' | '\u{034F}' | '\u{061C}' | '\u{115F}' | '\u{1160}' | '\u{17B4}' | '\u{17B5}'
        | '\u{180B}'..='\u{180F}'
        | '\u{200B}'..='\u{200F}'
        | '\u{2028}'..='\u{202E}'
        | '\u{2060}'..='\u{206F}'
        | '\u{3164}' | '\u{FEFF}' | '\u{FFA0}'
        | '\u{FFF9}'..='\u{FFFB}'
        | '\u{E0000}'..='\u{E0FFF}')
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hidden_characters_are_removed_and_ordinary_text_is_kept() {
        assert_eq!(clean("Tea\u{200B}pot\u{202E}\u{E0041}\u{0007}"), "Teapot");
        assert_eq!(clean("Café, 20 × 80 cm\n茶"), "Café, 20 × 80 cm\n茶");
    }

    #[test]
    fn condition_codes_round_trip() {
        for condition in Condition::ALL {
            assert_eq!(Condition::from_code(condition.code()), Some(condition));
        }
    }
}

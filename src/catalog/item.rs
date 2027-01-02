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
    /// The seller says there are none. An empty list alone only means none are recorded.
    pub no_known_faults: bool,
    pub unknowns: Vec<String>,
    pub source: Option<String>,
    pub photo: Option<String>,
}

pub(super) const COLUMNS: &str = "i.public_id, i.store_slug, s.name AS store_name, \
    i.category AS category_slug, c.name AS category_name, i.status, i.title, i.description, \
    i.price_minor, i.postage_minor, i.condition, i.size, i.measurements, i.faults, i.no_known_faults, \
    i.unknowns, i.source, i.photo";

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
        for text in [&mut self.size, &mut self.measurements, &mut self.source]
            .into_iter()
            .flatten()
        {
            *text = clean(text);
        }
        for text in self.faults.iter_mut().chain(&mut self.unknowns) {
            *text = clean(text);
        }
        self
    }
}

/// How many items [`get_many`] reads at once.
pub const LOOKUP_MAX: usize = 20;

/// Reads one item. Held and sold items are still readable, so an old link
/// explains itself. Drafts and items in stores that are not live are not.
pub async fn get(pool: &PgPool, public_id: &str) -> Result<Option<Item>, sqlx::Error> {
    Ok(get_many(pool, &[public_id.to_owned()]).await?.pop())
}

/// Reads up to [`LOOKUP_MAX`] items, in the order asked. Ids that lead nowhere are left out.
pub async fn get_many(pool: &PgPool, public_ids: &[String]) -> Result<Vec<Item>, sqlx::Error> {
    let ids: Vec<&str> = public_ids
        .iter()
        .take(LOOKUP_MAX)
        .map(String::as_str)
        .filter(|id| id.len() == 12 && id.bytes().all(|b| b.is_ascii_hexdigit()))
        .collect();
    if ids.is_empty() {
        return Ok(Vec::new());
    }
    let mut query = sqlx::QueryBuilder::new("SELECT ");
    query
        .push(COLUMNS)
        .push(TABLES)
        .push(" WHERE s.status = 'live' AND i.status <> 'draft' AND i.public_id = ANY(")
        .push_bind(&ids)
        .push(") ORDER BY array_position(")
        .push_bind(&ids)
        .push("::text[], i.public_id)");
    let items: Vec<Item> = query.build_query_as().fetch_all(pool).await?;
    Ok(items.into_iter().map(Item::cleaned).collect())
}

/// Removes control characters and the invisible ones that can hide or reorder text.
pub fn clean(text: &str) -> String {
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

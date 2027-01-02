use serde::Serialize;
use url::form_urlencoded;

use super::Condition;

pub const PER_PAGE_DEFAULT: u32 = 24;
const PER_PAGE_MAX: u32 = 50;
const QUERY_MAX_CHARS: usize = 200;
const VALUES_MAX: usize = 20;
const VALUE_MAX_CHARS: usize = 60;
/// 1,000,000.00, the same ceiling as the database.
const PRICE_MAX_MINOR: i64 = 100_000_000;

/// The condition filter value for items nobody has graded yet.
pub const NOT_GRADED: &str = "not-graded";

const KNOWN: &str =
    "q, category, condition, size, store, min_price, max_price, max_total, sort, page, per_page";

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Sort {
    /// Best match when there are search words, otherwise newest.
    #[default]
    Best,
    Newest,
    PriceAsc,
    PriceDesc,
}

impl Sort {
    pub const ALL: [Self; 4] = [Self::Best, Self::Newest, Self::PriceAsc, Self::PriceDesc];

    pub fn code(self) -> &'static str {
        match self {
            Self::Best => "best",
            Self::Newest => "newest",
            Self::PriceAsc => "price_asc",
            Self::PriceDesc => "price_desc",
        }
    }
}

/// One thing wrong with a search, in words the person or agent can act on.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Problem {
    pub field: String,
    pub message: String,
}

impl Problem {
    pub fn new(field: &str, message: impl Into<String>) -> Self {
        Self {
            field: field.to_owned(),
            message: message.into(),
        }
    }
}

/// A checked search. Values within one filter widen it, and separate filters narrow it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SearchParams {
    pub text: Option<String>,
    pub categories: Vec<String>,
    /// Condition codes, and [`NOT_GRADED`].
    pub conditions: Vec<String>,
    pub sizes: Vec<String>,
    pub stores: Vec<String>,
    pub min_price: Option<i64>,
    pub max_price: Option<i64>,
    /// The most that price and postage may cost together. Items with no postage set are left out.
    pub max_total: Option<i64>,
    pub sort: Sort,
    pub page: u32,
    pub per_page: u32,
}

impl Default for SearchParams {
    fn default() -> Self {
        Self {
            text: None,
            categories: Vec::new(),
            conditions: Vec::new(),
            sizes: Vec::new(),
            stores: Vec::new(),
            min_price: None,
            max_price: None,
            max_total: None,
            sort: Sort::default(),
            page: 1,
            per_page: PER_PAGE_DEFAULT,
        }
    }
}

impl SearchParams {
    pub const PAGE_MAX: u32 = 200;

    /// Reads a URL query string and lists everything wrong with it.
    ///
    /// An unknown name is a problem too: whoever writes `colour=red` should
    /// hear that it had no effect.
    pub fn parse(query: &str) -> (Self, Vec<Problem>) {
        Self::from_pairs(form_urlencoded::parse(query.as_bytes()))
    }

    /// The same, for names and values that arrive some other way.
    pub fn from_pairs(
        pairs: impl IntoIterator<Item = (impl AsRef<str>, impl AsRef<str>)>,
    ) -> (Self, Vec<Problem>) {
        let mut params = Self::default();
        let mut problems = Vec::new();

        for (name, value) in pairs {
            let (name, value) = (name.as_ref(), value.as_ref().trim());
            // A form sends its empty fields too.
            if value.is_empty() {
                continue;
            }
            if value.chars().any(char::is_control) {
                problems.push(Problem::new(name, "Remove the control characters."));
                continue;
            }
            match name {
                "q" if value.chars().count() > QUERY_MAX_CHARS => {
                    problems.push(Problem::new(
                        "q",
                        format!("Use at most {QUERY_MAX_CHARS} characters."),
                    ));
                }
                "q" => params.text = Some(value.to_owned()),
                "category" => add(&mut params.categories, "category", value, &mut problems),
                "size" => add(&mut params.sizes, "size", value, &mut problems),
                "store" => add(&mut params.stores, "store", value, &mut problems),
                "condition" if value == NOT_GRADED || Condition::from_code(value).is_some() => {
                    add(&mut params.conditions, "condition", value, &mut problems);
                }
                "condition" => {
                    let codes = Condition::ALL.map(Condition::code).join(", ");
                    problems.push(Problem::new(
                        "condition",
                        format!("Use one of: {codes}, {NOT_GRADED}."),
                    ));
                }
                "min_price" => read(&mut params.min_price, "min_price", pounds(value), &mut problems),
                "max_price" => read(&mut params.max_price, "max_price", pounds(value), &mut problems),
                "max_total" => read(&mut params.max_total, "max_total", pounds(value), &mut problems),
                "sort" => match Sort::ALL.into_iter().find(|s| s.code() == value) {
                    Some(sort) => params.sort = sort,
                    None => {
                        let codes = Sort::ALL.map(Sort::code).join(", ");
                        problems.push(Problem::new("sort", format!("Use one of: {codes}.")));
                    }
                },
                "page" => match whole_number(value, Self::PAGE_MAX) {
                    Ok(page) => params.page = page,
                    Err(message) => problems.push(Problem::new("page", message)),
                },
                "per_page" => match whole_number(value, PER_PAGE_MAX) {
                    Ok(per_page) => params.per_page = per_page,
                    Err(message) => problems.push(Problem::new("per_page", message)),
                },
                _ => {
                    let name: String = name.chars().take(VALUE_MAX_CHARS).collect();
                    problems.push(Problem::new(
                        &name,
                        format!("There is no such filter. Use: {KNOWN}."),
                    ));
                }
            }
        }

        if let (Some(min), Some(max)) = (params.min_price, params.max_price)
            && min > max
        {
            problems.push(Problem::new(
                "min_price",
                "The lowest price is above the highest price.",
            ));
        }
        (params, problems)
    }
}

/// An amount as people type it: 12 or 12.50.
pub fn decimal(minor: i64) -> String {
    format!("{}.{:02}", minor / 100, minor % 100)
}

fn add(values: &mut Vec<String>, field: &str, value: &str, problems: &mut Vec<Problem>) {
    if value.chars().count() > VALUE_MAX_CHARS {
        problems.push(Problem::new(
            field,
            format!("Use at most {VALUE_MAX_CHARS} characters."),
        ));
    } else if values.iter().any(|v| v == value) {
        // Asking twice changes nothing.
    } else if values.len() == VALUES_MAX {
        problems.push(Problem::new(field, format!("Choose at most {VALUES_MAX}.")));
    } else {
        values.push(value.to_owned());
    }
}

fn read(slot: &mut Option<i64>, field: &str, value: Option<i64>, problems: &mut Vec<Problem>) {
    match value {
        Some(value) => *slot = Some(value),
        None => problems.push(Problem::new(
            field,
            "Use an amount from 0 to 1000000, such as 20 or 12.50.",
        )),
    }
}

/// Reads an amount as people type it, and returns it in pence.
pub fn pounds(value: &str) -> Option<i64> {
    let (whole, part) = value.split_once('.').unwrap_or((value, ""));
    let digits = |s: &str| s.bytes().all(|b| b.is_ascii_digit());
    if whole.is_empty() || whole.len() > 7 || part.len() > 2 || !digits(whole) || !digits(part) {
        return None;
    }
    let minor = whole.parse::<i64>().ok()? * 100 + format!("{part:0<2}").parse::<i64>().ok()?;
    (minor <= PRICE_MAX_MINOR).then_some(minor)
}

fn whole_number(value: &str, max: u32) -> Result<u32, String> {
    value
        .parse()
        .ok()
        .filter(|n| (1..=max).contains(n))
        .ok_or_else(|| format!("Use a whole number from 1 to {max}."))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fields(query: &str) -> Vec<String> {
        SearchParams::parse(query)
            .1
            .into_iter()
            .map(|p| p.field)
            .collect()
    }

    #[test]
    fn a_full_search_is_read() {
        let query = "q=nike+trainers&category=clothes-accessories&condition=new&condition=not-graded\
                     &size=UK+6&store=good-turn&min_price=5.00&max_price=60.50&max_total=70&sort=price_asc&page=2&per_page=10";
        let (params, problems) = SearchParams::parse(query);
        assert_eq!(problems, []);
        assert_eq!((params.min_price, params.max_price), (Some(500), Some(6050)));
        assert_eq!(params.max_total, Some(7000));
        assert_eq!(params.text.as_deref(), Some("nike trainers"));
        assert_eq!(params.conditions, ["new", "not-graded"]);
        assert_eq!(
            (params.sizes, params.stores),
            (vec!["UK 6".into()], vec!["good-turn".into()])
        );
        assert_eq!(
            (params.sort, params.page, params.per_page),
            (Sort::PriceAsc, 2, 10)
        );
    }

    #[test]
    fn empty_form_fields_are_the_default_search() {
        let (params, problems) = SearchParams::parse("q=&min_price=&max_price=+&size=");
        assert_eq!((params, problems), (SearchParams::default(), vec![]));
    }

    #[test]
    fn prices() {
        for (text, minor) in [
            ("0", 0),
            ("12", 1200),
            ("12.5", 1250),
            ("12.05", 1205),
            ("1000000", PRICE_MAX_MINOR),
        ] {
            assert_eq!(pounds(text), Some(minor), "{text}");
        }
        for text in [
            "-1",
            "+1",
            "1e3",
            "12.345",
            ".5",
            "1,000",
            "1000000.01",
            "99999999999999999999",
            "NaN",
            "１",
        ] {
            assert_eq!(pounds(text), None, "{text}");
        }
    }

    #[test]
    fn each_bad_value_is_named() {
        assert_eq!(fields("sort=sideways"), ["sort"]);
        assert_eq!(fields("condition=mint"), ["condition"]);
        assert_eq!(fields("page=0&per_page=51"), ["page", "per_page"]);
        assert_eq!(fields("page=201"), ["page"]);
        assert_eq!(fields("min_price=cheap"), ["min_price"]);
        assert_eq!(fields("min_price=20&max_price=10"), ["min_price"]);
        assert_eq!(fields("q=a%00b"), ["q"]);
        assert_eq!(fields(&format!("q={}", "a".repeat(201))), ["q"]);
        let sizes: String = (0..21).map(|n| format!("size={n}&")).collect();
        assert_eq!(fields(&sizes), ["size"]);
    }

    #[test]
    fn unknown_names_are_problems() {
        assert_eq!(fields("colour=red"), ["colour"]);
    }
}

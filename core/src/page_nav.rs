//! 官方页面导航语义（`page.next` / `page.previous` / `page.goto` / `page.indicator`）。
//!
//! 这里只做纯计算，方便单测；真正的切页由 `profiles::switch_page` /
//! `profiles::goto_page` 完成。

/// 当前页在页组里的位置信息。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PagePosition {
	/// 0 基页码。
	pub index: usize,
	/// 页组总页数。
	pub total: usize,
}

impl PagePosition {
	/// 官方 `PageIndex` 是 0 基；越界时返回 `None`（官方会给出无效目标提示，
	/// 不会静默跳到别的页）。
	pub fn from_index(index: usize, total: usize) -> Option<Self> {
		(index < total).then_some(Self { index, total })
	}

	/// 1 基显示页码（`Page Indicator` 与页切换器都用它）。
	pub fn display(&self) -> usize {
		self.index + 1
	}

	/// 页组内是否还有下一页。
	pub fn has_next(&self) -> bool {
		self.index + 1 < self.total
	}

	/// 页组内是否还有上一页。
	pub fn has_previous(&self) -> bool {
		self.index > 0
	}

	/// 官方翻页是循环的：最后一页的 Next 回到第 1 页，第 1 页的 Previous
	/// 回到最后一页。`PageIndex` 越界才是无效目标。
	pub fn next(&self) -> Option<usize> {
		(self.total > 1).then_some((self.index + 1) % self.total)
	}

	pub fn previous(&self) -> Option<usize> {
		(self.total > 1).then_some((self.index + self.total - 1) % self.total)
	}
}

/// 把 `PageIndex` 设置值（可能是数字、字符串或浮点）解析成 0 基下标。
///
/// 官方保存为整数；迁移数据里偶尔是字符串或浮点，这里一起兼容。
pub fn parse_page_index(value: &serde_json::Value) -> Option<usize> {
	match value {
		serde_json::Value::Number(number) => number
			.as_u64()
			.map(|n| n as usize)
			.or_else(|| number.as_f64().filter(|n| *n >= 0.0).map(|n| n as usize)),
		serde_json::Value::String(text) => text.trim().parse().ok(),
		_ => None,
	}
}

/// `Page Indicator` 的标题：官方显示 `1/3` 这种形式。
pub fn indicator_title(position: PagePosition) -> String {
	format!("{}/{}", position.display(), position.total)
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn wraps_at_both_ends() {
		let middle = PagePosition::from_index(1, 3).unwrap();
		assert_eq!(middle.next(), Some(2));
		assert_eq!(middle.previous(), Some(0));
		let last = PagePosition::from_index(2, 3).unwrap();
		assert_eq!(last.next(), Some(0));
		let first = PagePosition::from_index(0, 3).unwrap();
		assert_eq!(first.previous(), Some(2));
		assert!(last.has_previous() && !last.has_next());
		assert!(first.has_next() && !first.has_previous());
	}

	#[test]
	fn single_page_has_no_navigation() {
		let only = PagePosition::from_index(0, 1).unwrap();
		assert_eq!(only.next(), None);
		assert_eq!(only.previous(), None);
	}

	#[test]
	fn rejects_out_of_range_index() {
		assert!(PagePosition::from_index(3, 3).is_none());
	}

	#[test]
	fn parses_numeric_and_string_indexes() {
		assert_eq!(parse_page_index(&serde_json::json!(2)), Some(2));
		assert_eq!(parse_page_index(&serde_json::json!("1")), Some(1));
		assert_eq!(parse_page_index(&serde_json::json!(1.0)), Some(1), "浮点也能读");
		assert_eq!(parse_page_index(&serde_json::json!(-1)), None);
		assert_eq!(parse_page_index(&serde_json::json!(-1.5)), None);
		assert_eq!(parse_page_index(&serde_json::json!(null)), None);
	}

	#[test]
	fn indicator_shows_one_based_page_number() {
		assert_eq!(indicator_title(PagePosition::from_index(0, 3).unwrap()), "1/3");
		assert_eq!(indicator_title(PagePosition::from_index(2, 3).unwrap()), "3/3");
	}
}

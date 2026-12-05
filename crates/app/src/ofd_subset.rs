//! 按所选页面的引用重建原生 OFD 包。

use crate::pages::{ExportPage, Rotation};
use ofdrw::{OfdDocument, PageInfo};
use roxmltree::{Document, Node, NodeId};
use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::ops::Range;

type Ids = BTreeSet<u64>;

pub fn extract(
    source: &OfdDocument,
    pages: &[PageInfo],
    selected: &[ExportPage],
) -> Result<OfdDocument, String> {
    if selected.is_empty()
        || selected
            .iter()
            .any(|p| p.source_page == 0 || p.source_page as usize > pages.len())
    {
        return Err("所选页码超出范围".into());
    }
    let mut seen_pages = HashSet::with_capacity(selected.len());
    let mut body_order: Vec<(usize, Vec<u64>)> = Vec::new();
    let mut seen_bodies = BTreeSet::new();
    for item in selected {
        if !seen_pages.insert(item.source_page) {
            return Err("原生 OFD 导出暂不支持重复页，请导出为 PDF".into());
        }
        let info = &pages[item.source_page as usize - 1];
        let page_id = parse_id(&info.id)?;
        if let Some((last_body, ids)) = body_order.last_mut() {
            if *last_body == info.document_index {
                ids.push(page_id);
                continue;
            }
        }
        if !seen_bodies.insert(info.document_index) {
            return Err("跨多个 OFD 文档体交错重排暂不支持原生 OFD 导出，请导出为 PDF".into());
        }
        body_order.push((info.document_index, vec![page_id]));
    }

    let mut archive = Archive::new(source)?;
    if archive.names.contains_key("ofdentries.xml")
        || !source.signatures().map_err(|e| e.to_string())?.is_empty()
    {
        return Err("带电子签名或完整性清单的 OFD 请导出为 PDF".into());
    }

    let main = source_xml(source, "OFD.xml")?;
    let manifest = parse(main)?;
    let body_map: BTreeMap<usize, &[u64]> = body_order
        .iter()
        .map(|(doc_idx, ids)| (*doc_idx, ids.as_slice()))
        .collect();
    let doc_bodies: Vec<Node<'_, '_>> = manifest
        .root_element()
        .children()
        .filter(|node| is(*node, "DocBody"))
        .collect();
    let mut kept_body_xml: BTreeMap<usize, String> = BTreeMap::new();
    for (index, &body) in doc_bodies.iter().enumerate() {
        let Some(&ordered_ids) = body_map.get(&index) else {
            continue;
        };
        if body
            .children()
            .filter(Node::is_element)
            .any(|node| !is(node, "DocInfo") && !is(node, "DocRoot"))
        {
            return Err("原生 OFD 导出暂不支持该文档的历史版本或扩展".into());
        }
        let mut body_remove = Vec::new();
        if let Some(info) = child(body, "DocInfo") {
            body_remove.extend(
                info.children()
                    .filter(|node| is(*node, "Cover"))
                    .map(|cover| {
                        (cover.range().start - body.range().start)
                            ..(cover.range().end - body.range().start)
                    }),
            );
        }
        let root = archive.resolve("", required_text(body, "DocRoot")?)?;
        archive.select_body(&root, ordered_ids)?;
        let body_text = &main[body.range()];
        kept_body_xml.insert(index, strip(body_text, body_remove));
    }
    if let (Some(first), Some(last)) = (doc_bodies.first(), doc_bodies.last()) {
        let mut rebuilt = String::new();
        for (doc_idx, _) in &body_order {
            if let Some(fragment) = kept_body_xml.get(doc_idx) {
                rebuilt.push_str(fragment);
            }
        }
        let updated_main = replace_ranges(main, vec![(first.range().start..last.range().end, rebuilt)]);
        archive.update("OFD.xml", updated_main)?;
    }

    let mut result = archive.finish()?;
    let actual = result.pages().map_err(|e| e.to_string())?;
    let expected = selected
        .iter()
        .map(|item| &pages[item.source_page as usize - 1]);
    if !actual
        .iter()
        .map(|page| (&page.path, &page.id))
        .eq(expected.map(|page| (&page.path, &page.id)))
    {
        return Err("生成的 OFD 页序校验失败".into());
    }
    for (new_idx, item) in selected.iter().enumerate() {
        if item.rotation != Rotation::Deg0 {
            result
                .rotate_page(new_idx, item.rotation.degrees())
                .map_err(|e| format!("OFD 页面旋转失败：{e}"))?;
        }
    }
    if let Some(issue) = result
        .validate_references()
        .map_err(|e| e.to_string())?
        .first()
    {
        return Err(format!("OFD 引用校验失败，请导出为 PDF：{}", issue.message));
    }
    Ok(result)
}

struct Archive<'a> {
    source: &'a OfdDocument,
    names: BTreeMap<String, &'a str>,
    files: BTreeSet<String>,
    edits: BTreeMap<String, Cow<'a, str>>,
    resources: BTreeMap<String, Ids>,
    attachment_files: BTreeSet<String>,
}

impl<'a> Archive<'a> {
    fn new(source: &'a OfdDocument) -> Result<Self, String> {
        let mut names = BTreeMap::new();
        for name in source.entry_names() {
            if names.insert(name.to_ascii_lowercase(), name).is_some() {
                return Err("OFD 中存在大小写冲突的文件名".into());
            }
        }
        Ok(Self {
            source,
            names,
            files: BTreeSet::new(),
            edits: BTreeMap::new(),
            resources: BTreeMap::new(),
            attachment_files: BTreeSet::new(),
        })
    }

    fn resolve(&self, base: &str, path: &str) -> Result<String, String> {
        let path = normalize(base, path)?;
        self.names
            .get(&path.to_ascii_lowercase())
            .map(|name| (*name).into())
            .ok_or_else(|| format!("OFD 缺少引用文件：{path}"))
    }

    fn update(&mut self, path: &str, text: impl Into<Cow<'a, str>>) -> Result<(), String> {
        let text = text.into();
        if self
            .edits
            .get(path)
            .is_some_and(|previous| *previous != text)
        {
            return Err(format!("多个文档体共用无法独立提取的清单：{path}"));
        }
        self.edits.insert(path.into(), text);
        Ok(())
    }

    fn select_body(&mut self, path: &str, ordered_selected: &[u64]) -> Result<(), String> {
        let selected: Ids = ordered_selected.iter().copied().collect();
        let xml = source_xml(self.source, path)?;
        let doc = parse(xml)?;
        let root = doc.root_element();
        let base = directory(path);
        if root.children().filter(Node::is_element).any(|node| {
            !matches!(
                node.tag_name().name(),
                "CommonData"
                    | "Pages"
                    | "Annotations"
                    | "Attachments"
                    | "Outlines"
                    | "Bookmarks"
                    | "Actions"
                    | "Permissions"
                    | "VPreferences"
            )
        }) {
            return Err("原生 OFD 导出暂不支持该文档的扩展，请导出为 PDF".into());
        }

        let mut remove = Vec::new();
        let mut content = BTreeSet::new();
        let mut resources = BTreeSet::new();
        let mut templates = BTreeMap::new();
        let mut excluded = Ids::new();
        let tree = child(root, "Pages").ok_or("OFD 缺少页面清单")?;
        let page_nodes: Vec<Node<'_, '_>> = tree.children().filter(|node| is(*node, "Page")).collect();
        let mut kept_page_slices: BTreeMap<u64, &str> = BTreeMap::new();
        for &page in &page_nodes {
            let id = node_id(page)?;
            if selected.contains(&id) {
                content.insert(self.resolve(base, required_attr(page, "BaseLoc")?)?);
                kept_page_slices.insert(id, &xml[page.range()]);
            } else {
                excluded.insert(id);
            }
        }
        let pages_replacement = if let (Some(first), Some(last)) = (page_nodes.first(), page_nodes.last()) {
            let mut rebuilt = String::new();
            for id in ordered_selected {
                let fragment = kept_page_slices
                    .get(id)
                    .ok_or_else(|| format!("OFD 缺少所选页面：{id}"))?;
                rebuilt.push_str(fragment);
            }
            Some((first.range().start..last.range().end, rebuilt))
        } else {
            None
        };
        let navigation = Navigation::new(root, excluded, &mut remove);
        navigation.prune_document(root, &mut remove);

        if let Some(common) = child(root, "CommonData") {
            for item in common.children().filter(Node::is_element) {
                match item.tag_name().name() {
                    "PublicRes" | "DocumentRes" => {
                        resources.insert(self.resolve(base, text(item)?)?);
                    }
                    "TemplatePage" => {
                        if templates.insert(node_id(item)?, item).is_some() {
                            return Err("OFD 模板页 ID 重复".into());
                        }
                    }
                    "PageArea" | "MaxUnitID" | "DefaultCS" => {}
                    _ => return Err("原生 OFD 导出暂不支持该文档的公共数据扩展".into()),
                }
            }
        }

        if let Some(link) = child(root, "Annotations") {
            let list_path = self.resolve(base, text(link)?)?;
            let list_xml = source_xml(self.source, &list_path)?;
            let list = parse(list_xml)?;
            let mut annotations_to_remove = Vec::new();
            for record in list
                .root_element()
                .children()
                .filter(|node| is(*node, "Page"))
            {
                let id = parse_id(required_attr(record, "PageID")?)?;
                if selected.contains(&id) {
                    content.insert(
                        self.resolve(directory(&list_path), required_text(record, "FileLoc")?)?,
                    );
                } else {
                    annotations_to_remove.push(record.range());
                }
            }
            self.update(&list_path, strip(list_xml, annotations_to_remove))?;
        }

        let mut used = Ids::new();
        let mut max_id = max_object_id(root);
        if let Some(link) = child(root, "Attachments") {
            max_id = max_id.max(self.keep_attachments(base, text(link)?)?);
        }
        collect_resource_ids(root, &mut used);
        let mut visited = BTreeSet::new();
        let mut used_templates = Ids::new();
        while let Some(file) = content.pop_first() {
            if !visited.insert(file.clone()) {
                continue;
            }
            let xml = source_xml(self.source, &file)?;
            let parsed = parse(xml)?;
            let root = parsed.root_element();
            let mut remove_actions = Vec::new();
            navigation.prune_actions(root, &mut remove_actions);
            // 即使无需编辑，也记录处理结果，检查共享模板或页面的改动是否一致。
            if remove_actions.is_empty() {
                self.update(&file, xml)?;
            } else {
                self.update(&file, strip(xml, remove_actions))?;
            }
            max_id = max_id.max(max_object_id(root));
            collect_resource_ids(root, &mut used);
            for node in root.descendants().filter(Node::is_element) {
                if is(node, "PageRes") {
                    resources.insert(self.resolve(directory(&file), text(node)?)?);
                } else if is(node, "Template") {
                    let id = parse_id(required_attr(node, "TemplateID")?)?;
                    if used_templates.insert(id) {
                        let template = templates.get(&id).ok_or("OFD 缺少引用的模板页")?;
                        let template_path = required_attr(*template, "BaseLoc")?;
                        content.insert(self.resolve(base, template_path)?);
                    }
                }
            }
        }
        remove.extend(
            templates
                .into_iter()
                .filter(|(id, _)| !used_templates.contains(id))
                .map(|(_, node)| node.range()),
        );
        // 绘制参数和复合图形也可能引用其他资源。
        loop {
            let count = used.len();
            for file in &resources {
                let doc = parse(source_xml(self.source, file)?)?;
                for item in resource_items(&doc) {
                    if used.contains(&node_id(item)?) {
                        collect_resource_ids(item, &mut used);
                        max_id = max_id.max(max_object_id(item));
                    }
                }
            }
            if used.len() == count {
                break;
            }
        }
        for file in resources {
            self.resources.entry(file).or_default().extend(&used);
        }
        let mut edits: Vec<(Range<usize>, String)> =
            remove.into_iter().map(|range| (range, String::new())).collect();
        if let Some(pages_edit) = pages_replacement {
            edits.push(pages_edit);
        }
        let mut document = replace_ranges(xml, edits);
        let parsed = parse(&document)?;
        if let Some(node) = child(parsed.root_element(), "CommonData")
            .and_then(|data| child(data, "MaxUnitID"))
            .and_then(|limit| limit.children().find(Node::is_text))
        {
            let declared = parse_id(node.text().unwrap_or(""))?;
            if declared < max_id {
                let range = node.range();
                document.replace_range(range, &max_id.to_string());
            }
        }
        self.update(path, document)
    }

    fn keep_attachments(&mut self, base: &str, location: &str) -> Result<u64, String> {
        let path = self.resolve(base, location)?;
        let list = parse(source_xml(self.source, &path)?)?;
        let root = list.root_element();
        if !is(root, "Attachments") {
            return Err(format!("OFD 附件清单无效：{path}"));
        }
        for item in root.children().filter(|node| is(*node, "Attachment")) {
            let file = self.resolve(directory(&path), required_text(item, "FileLoc")?)?;
            self.attachment_files.insert(file);
        }
        self.files.insert(path);
        Ok(max_object_id(root))
    }

    fn finish(mut self) -> Result<OfdDocument, String> {
        for (path, used) in std::mem::take(&mut self.resources) {
            let xml = source_xml(self.source, &path)?;
            let doc = parse(xml)?;
            let base = match doc.root_element().attribute("BaseLoc") {
                Some(location) => normalize(directory(&path), location)?,
                None => directory(&path).into(),
            };
            let mut remove = Vec::new();
            for item in resource_items(&doc) {
                if !used.contains(&node_id(item)?) {
                    remove.push(item.range());
                    continue;
                }
                for node in item.descendants().filter(Node::is_element) {
                    if is(node, "FontFile") || is(node, "MediaFile") {
                        self.files.insert(self.resolve(&base, text(node)?)?);
                    }
                    if is(node, "ColorSpace") {
                        if let Some(file) = node.attribute("Profile") {
                            self.files.insert(self.resolve(&base, file)?);
                        }
                    }
                }
            }
            self.update(&path, strip(xml, remove))?;
        }

        for path in &self.attachment_files {
            if let Some(edited) = self.edits.get(path) {
                if edited.as_ref() != source_xml(self.source, path)? {
                    return Err(format!("OFD 附件与需要改写的文件共用路径：{path}"));
                }
            }
        }
        self.files.extend(self.attachment_files);
        let mut result = OfdDocument::new();
        for path in result.entry_names().map(str::to_owned).collect::<Vec<_>>() {
            result.remove_entry(&path).map_err(|e| e.to_string())?;
        }
        for path in self
            .files
            .into_iter()
            .filter(|path| !self.edits.contains_key(path))
        {
            let data = self
                .source
                .entry(&path)
                .map_err(|e| e.to_string())?
                .ok_or_else(|| format!("OFD 缺少引用文件：{path}"))?;
            result
                .set_entry(&path, data.to_vec())
                .map_err(|e| e.to_string())?;
        }
        for (path, xml) in self.edits {
            result
                .set_entry(&path, xml.into_owned().into_bytes())
                .map_err(|e| e.to_string())?;
        }
        Ok(result)
    }
}

struct Navigation<'a> {
    excluded_pages: Ids,
    excluded_bookmarks: BTreeSet<&'a str>,
}

impl<'a> Navigation<'a> {
    fn new(root: Node<'a, '_>, excluded_pages: Ids, remove: &mut Vec<Range<usize>>) -> Self {
        let mut navigation = Self {
            excluded_pages,
            excluded_bookmarks: BTreeSet::new(),
        };
        if let Some(list) = child(root, "Bookmarks") {
            let before = remove.len();
            for bookmark in list.children().filter(|node| is(*node, "Bookmark")) {
                if navigation.excludes_destination(child(bookmark, "Dest")) {
                    navigation
                        .excluded_bookmarks
                        .extend(bookmark.attribute("Name"));
                    remove.push(bookmark.range());
                }
            }
            if remove.len() - before == list.children().filter(Node::is_element).count()
                && remove.len() > before
            {
                remove.truncate(before);
                remove.push(list.range());
            }
        }
        navigation
    }

    fn excludes_destination(&self, dest: Option<Node<'_, '_>>) -> bool {
        dest.and_then(|node| node.attribute("PageID"))
            .and_then(|id| id.parse::<u64>().ok())
            .is_some_and(|id| self.excluded_pages.contains(&id))
    }

    fn prune_actions(&self, root: Node<'_, '_>, remove: &mut Vec<Range<usize>>) -> HashSet<NodeId> {
        let mut removed_lists = HashSet::new();
        if self.excluded_pages.is_empty() {
            return removed_lists;
        }
        for list in root.descendants().filter(|node| is(*node, "Actions")) {
            let before = remove.len();
            let mut children = 0;
            for action in list.children().filter(Node::is_element) {
                children += 1;
                if is(action, "Action")
                    && child(action, "Goto").is_some_and(|goto| {
                        self.excludes_destination(child(goto, "Dest"))
                            || child(goto, "Bookmark")
                                .and_then(|node| node.attribute("Name"))
                                .is_some_and(|name| self.excluded_bookmarks.contains(name))
                    })
                {
                    remove.push(action.range());
                }
            }
            if remove.len() > before && remove.len() - before == children {
                remove.truncate(before);
                remove.push(list.range());
                removed_lists.insert(list.id());
            }
        }
        removed_lists
    }

    fn prune_document(&self, root: Node<'_, '_>, remove: &mut Vec<Range<usize>>) {
        if self.excluded_pages.is_empty() {
            return;
        }
        let mut removed = self.prune_actions(root, remove);
        let Some(list) = child(root, "Outlines") else {
            return;
        };
        let outlines: Vec<_> = list
            .descendants()
            .filter(|node| is(*node, "OutlineElem"))
            .collect();
        let mut changed = HashSet::new();
        for outline in outlines.into_iter().rev() {
            let mut children = outline.children().filter(Node::is_element).peekable();
            if children.peek().is_some()
                && children.clone().all(|node| removed.contains(&node.id()))
            {
                removed.insert(outline.id());
                remove.push(outline.range());
            } else if children
                .filter(|node| is(*node, "OutlineElem"))
                .any(|node| removed.contains(&node.id()) || changed.contains(&node.id()))
            {
                // Count 是后代叶节点的可选参考值，子树变化后清除旧值。
                changed.insert(outline.id());
                if let Some(count) = outline.attribute_node("Count") {
                    remove.push(count.range());
                }
            }
        }
        let mut elements = list.children().filter(Node::is_element).peekable();
        if elements.peek().is_some() && elements.all(|node| removed.contains(&node.id())) {
            remove.push(list.range());
        }
    }
}

fn collect_resource_ids(root: Node<'_, '_>, used: &mut Ids) {
    for node in root.descendants().filter(Node::is_element) {
        for attr in node.attributes() {
            if attr.namespace().is_none()
                && matches!(
                    attr.name(),
                    "DrawParam"
                        | "Relative"
                        | "ColorSpace"
                        | "Font"
                        | "ResourceID"
                        | "ImageMask"
                        | "Mask"
                        | "Thumbnail"
                        | "Substitution"
                        | "ResourceRef"
                        | "RefID"
                )
            {
                used.extend(attr.value().trim().parse::<u64>());
            }
        }
        if is(node, "DefaultCS") {
            used.extend(node.text().unwrap_or("").trim().parse::<u64>());
        }
    }
}

fn max_object_id(root: Node<'_, '_>) -> u64 {
    root.descendants()
        .filter_map(|node| node.attribute("ID")?.trim().parse().ok())
        .max()
        .unwrap_or_default()
}

fn resource_items<'a, 'input>(doc: &'a Document<'input>) -> impl Iterator<Item = Node<'a, 'input>> {
    doc.root_element()
        .children()
        .filter(Node::is_element)
        .flat_map(|group| group.children().filter(Node::is_element))
}

fn source_xml<'a>(source: &'a OfdDocument, path: &str) -> Result<&'a str, String> {
    let data = source
        .entry(path)
        .map_err(|e| e.to_string())?
        .ok_or_else(|| format!("OFD 缺少引用文件：{path}"))?;
    std::str::from_utf8(data).map_err(|_| format!("OFD 的 XML 编码暂不支持：{path}"))
}

fn parse(xml: &str) -> Result<Document<'_>, String> {
    Document::parse(xml).map_err(|e| format!("无效的 OFD XML：{e}"))
}

fn strip(xml: &str, ranges: Vec<Range<usize>>) -> String {
    replace_ranges(
        xml,
        ranges
            .into_iter()
            .map(|range| (range, String::new()))
            .collect(),
    )
}

fn replace_ranges(xml: &str, mut edits: Vec<(Range<usize>, String)>) -> String {
    edits.sort_unstable_by_key(|(range, _)| (range.start, std::cmp::Reverse(range.end)));
    let mut result = String::with_capacity(xml.len());
    let mut end = 0;
    for (range, replacement) in edits {
        if end <= range.start {
            result.push_str(&xml[end..range.start]);
            result.push_str(&replacement);
            end = range.end;
        } else {
            end = end.max(range.end);
        }
    }
    result.push_str(&xml[end..]);
    result
}

fn is(node: Node<'_, '_>, name: &str) -> bool {
    node.is_element()
        && node.tag_name().name() == name
        && matches!(
            node.tag_name().namespace(),
            None | Some("http://www.ofdspec.org" | "http://www.ofdspec.org/2016")
        )
}

fn child<'a, 'input>(node: Node<'a, 'input>, name: &str) -> Option<Node<'a, 'input>> {
    node.children().find(|child| is(*child, name))
}

fn required_text<'a>(node: Node<'a, '_>, name: &str) -> Result<&'a str, String> {
    text(child(node, name).ok_or_else(|| format!("OFD 缺少 {name}"))?)
}

fn text<'a>(node: Node<'a, '_>) -> Result<&'a str, String> {
    node.text()
        .map(str::trim)
        .filter(|text| !text.is_empty())
        .ok_or_else(|| format!("OFD 的 {} 为空", node.tag_name().name()))
}

fn required_attr<'a>(node: Node<'a, '_>, name: &str) -> Result<&'a str, String> {
    node.attribute(name)
        .ok_or_else(|| format!("OFD 缺少 {name}"))
}

fn node_id(node: Node<'_, '_>) -> Result<u64, String> {
    parse_id(required_attr(node, "ID")?)
}

fn parse_id(id: &str) -> Result<u64, String> {
    id.trim().parse().map_err(|_| format!("OFD 标识无效：{id}"))
}

fn directory(path: &str) -> &str {
    path.rsplit_once('/').map_or("", |(dir, _)| dir)
}

fn normalize(base: &str, path: &str) -> Result<String, String> {
    let path = path.trim();
    if path.contains(['\\', ':', '\0']) {
        return Err(format!("OFD 路径无效：{path}"));
    }
    let mut parts: Vec<&str> = if base.is_empty() || path.starts_with('/') {
        Vec::new()
    } else {
        base.split('/').collect()
    };
    for part in path.split('/') {
        match part {
            "" | "." => {}
            ".." if parts.pop().is_none() => return Err(format!("OFD 路径越出包根目录：{path}")),
            ".." => {}
            _ => parts.push(part),
        }
    }
    Ok(parts.join("/"))
}

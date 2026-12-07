//! 按所选页面的引用重建原生 OFD 包，并在存在电子签章时将所选页印章外观固化为静态前景图元。

use crate::ofd_seal::{ResolvedStamp, SealExtractor, SealImage, StampResolution};
use crate::pages::{ExportPage, Rotation};
use ofdrw::{OfdDocument, PageInfo};
use roxmltree::{Document, Node, NodeId};
use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::ops::Range;

type Ids = BTreeSet<u64>;

/// 打开 OFD 时扫描出的导出风险元数据（用于卡片标记与导出前风险确认）。
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct OfdExportMetadata {
    pub has_signatures: bool,
    pub has_versions: bool,
    pub has_integrity_manifest: bool,
    pub has_stripped_extensions: bool,
    /// 含电子签章外观的源页码（1-based，对应 `ExportPage.source_page`）。
    pub stamped_source_pages: BTreeSet<u32>,
}

impl OfdExportMetadata {
    pub fn needs_confirmation(&self) -> bool {
        self.has_signatures
            || self.has_versions
            || self.has_integrity_manifest
            || self.has_stripped_extensions
            || !self.stamped_source_pages.is_empty()
    }
}

/// 原生 OFD 子集导出结果及其签章/结构变更摘要。
pub struct SubsetResult {
    pub document: OfdDocument,
    pub flattened_stamps: usize,
    /// 已成功固化印章外观的新文件页码（1-based，去重升序）。
    pub flattened_pages: Vec<u32>,
    /// 检测到签章位置但未能提取图像的签章数量。
    pub unflattened_stamps: usize,
    /// 存在未能提取印章的新文件页码（1-based，去重升序）。
    pub unflattened_pages: Vec<u32>,
    pub removed_signatures: bool,
    pub removed_versions: bool,
    pub removed_integrity_manifest: bool,
    pub removed_extensions: bool,
    /// 导出复检发现的非致命提示（写入诊断日志提醒用户核对）。
    pub reference_warnings: Vec<String>,
}

/// 扫描 OFD 文档中的签章页、历史版本、完整性清单与将被剥离的扩展节点。
pub fn inspect(source: &OfdDocument, pages: &[PageInfo]) -> OfdExportMetadata {
    let mut meta = OfdExportMetadata::default();
    let mut names = BTreeMap::new();
    for name in source.entry_names() {
        names.insert(name.to_ascii_lowercase(), name);
    }
    meta.has_integrity_manifest = names.contains_key("ofdentries.xml");

    let mut page_lookup: BTreeMap<(usize, u64), u32> = BTreeMap::new();
    for (idx, info) in pages.iter().enumerate() {
        if let Ok(page_id) = parse_id(&info.id) {
            page_lookup.insert((info.document_index, page_id), (idx + 1) as u32);
        }
    }

    if let Ok(signatures) = source.signatures() {
        if !signatures.is_empty() {
            meta.has_signatures = true;
        }
        for sig in &signatures {
            for stamp in &sig.stamps {
                if let Ok(page_id) = parse_id(&stamp.page_ref) {
                    if let Some(&source_page) = page_lookup.get(&(sig.document_index, page_id)) {
                        meta.stamped_source_pages.insert(source_page);
                    }
                }
            }
        }
    }

    let Ok(main) = source_xml(source, "OFD.xml") else {
        return meta;
    };
    let Ok(manifest) = parse(main) else {
        return meta;
    };
    for body in manifest
        .root_element()
        .children()
        .filter(|node| is(*node, "DocBody"))
    {
        for node in body.children().filter(Node::is_element) {
            match node.tag_name().name() {
                "DocInfo" | "DocRoot" => {}
                "Signatures" => meta.has_signatures = true,
                "Versions" => meta.has_versions = true,
                _ => meta.has_stripped_extensions = true,
            }
        }
        let Ok(doc_root_text) = required_text(body, "DocRoot") else {
            continue;
        };
        let Ok(doc_root_norm) = normalize("", doc_root_text) else {
            continue;
        };
        let Some(&doc_root_actual) = names.get(&doc_root_norm.to_ascii_lowercase()) else {
            continue;
        };
        let Ok(doc_xml) = source_xml(source, doc_root_actual) else {
            continue;
        };
        let Ok(doc) = parse(doc_xml) else {
            continue;
        };
        let root = doc.root_element();
        for node in root.children().filter(Node::is_element) {
            if !matches!(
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
            ) {
                meta.has_stripped_extensions = true;
            }
        }
        if let Some(common) = child(root, "CommonData") {
            for item in common.children().filter(Node::is_element) {
                if !matches!(
                    item.tag_name().name(),
                    "PublicRes"
                        | "DocumentRes"
                        | "TemplatePage"
                        | "PageArea"
                        | "MaxUnitID"
                        | "DefaultCS"
                ) {
                    meta.has_stripped_extensions = true;
                }
            }
        }
    }

    meta
}

#[cfg(test)]
pub fn extract(
    source: &OfdDocument,
    pages: &[PageInfo],
    selected: &[ExportPage],
) -> Result<OfdDocument, String> {
    extract_with_summary(source, pages, selected).map(|result| result.document)
}

pub fn extract_with_summary(
    source: &OfdDocument,
    pages: &[PageInfo],
    selected: &[ExportPage],
) -> Result<SubsetResult, String> {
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
    let mut selected_page_info: BTreeMap<(usize, u64), (usize, u32)> = BTreeMap::new();
    for (new_idx, item) in selected.iter().enumerate() {
        if !seen_pages.insert(item.source_page) {
            return Err("原生 OFD 导出暂不支持重复页，请导出为 PDF".into());
        }
        let source_index = item.source_page as usize - 1;
        let info = &pages[source_index];
        let page_id = parse_id(&info.id)?;
        selected_page_info.insert((info.document_index, page_id), (source_index, (new_idx + 1) as u32));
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
    let removed_integrity_manifest = archive.names.contains_key("ofdentries.xml");
    let signatures = source.signatures().unwrap_or_default();
    let mut removed_signatures = !signatures.is_empty();
    let mut removed_versions = false;
    let mut removed_extensions = false;

    // 预先提取落在所选页上的电子印章外观；无法提取的私有章记录页码并告警，不中断整次导出。
    let mut seal_extractor = SealExtractor::default();
    let mut stamps_by_body: BTreeMap<usize, BTreeMap<u64, Vec<ResolvedStamp>>> = BTreeMap::new();
    let mut flattened_stamps = 0usize;
    let mut flattened_pages = BTreeSet::new();
    let mut unflattened_stamps = 0usize;
    let mut unflattened_pages = BTreeSet::new();
    let mut reference_warnings = Vec::new();
    for signature in &signatures {
        for stamp in &signature.stamps {
            let Ok(page_id) = parse_id(&stamp.page_ref) else {
                continue;
            };
            let Some(&(source_index, new_page)) =
                selected_page_info.get(&(signature.document_index, page_id))
            else {
                continue;
            };
            match seal_extractor.resolve_stamp(source, source_index, signature, stamp) {
                StampResolution::Flattened(resolved) => {
                    stamps_by_body
                        .entry(signature.document_index)
                        .or_default()
                        .entry(page_id)
                        .or_default()
                        .push(resolved);
                    flattened_stamps += 1;
                    flattened_pages.insert(new_page);
                }
                StampResolution::NoVisual => {}
                StampResolution::Unextractable(reason) => {
                    unflattened_stamps += 1;
                    unflattened_pages.insert(new_page);
                    reference_warnings.push(format!(
                        "新文件第 {new_page} 页签章（{}）未能固化：{reason}",
                        stamp.id
                    ));
                }
            }
        }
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
        let mut body_remove = Vec::new();
        for node in body.children().filter(Node::is_element) {
            match node.tag_name().name() {
                "DocInfo" | "DocRoot" => {}
                "Signatures" => {
                    removed_signatures = true;
                    body_remove.push(
                        (node.range().start - body.range().start)
                            ..(node.range().end - body.range().start),
                    );
                }
                "Versions" => {
                    removed_versions = true;
                    body_remove.push(
                        (node.range().start - body.range().start)
                            ..(node.range().end - body.range().start),
                    );
                }
                _ => {
                    removed_extensions = true;
                    body_remove.push(
                        (node.range().start - body.range().start)
                            ..(node.range().end - body.range().start),
                    );
                }
            }
        }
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
        if archive.select_body(&root, ordered_ids, stamps_by_body.get(&index))? {
            removed_extensions = true;
        }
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
        let updated_main =
            replace_ranges(main, vec![(first.range().start..last.range().end, rebuilt)]);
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
    // 差量记录引用校验提示：不因原文件本身自带的小瑕疵中断导出，但写入诊断日志便于核对。
    let source_issues: HashSet<String> = source
        .validate_references()
        .unwrap_or_default()
        .into_iter()
        .map(|issue| issue.message)
        .collect();
    if let Ok(issues) = result.validate_references() {
        for issue in issues {
            if !source_issues.contains(&issue.message) {
                reference_warnings.push(format!("OFD 引用校验提示：{}", issue.message));
            }
        }
    }
    Ok(SubsetResult {
        document: result,
        flattened_stamps,
        flattened_pages: flattened_pages.into_iter().collect(),
        unflattened_stamps,
        unflattened_pages: unflattened_pages.into_iter().collect(),
        removed_signatures,
        removed_versions,
        removed_integrity_manifest,
        removed_extensions,
        reference_warnings,
    })
}

struct Archive<'a> {
    source: &'a OfdDocument,
    names: BTreeMap<String, &'a str>,
    files: BTreeSet<String>,
    edits: BTreeMap<String, Cow<'a, str>>,
    binary_entries: BTreeMap<String, Vec<u8>>,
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
            binary_entries: BTreeMap::new(),
            resources: BTreeMap::new(),
            attachment_files: BTreeSet::new(),
        })
    }

    fn path_taken(&self, path: &str) -> bool {
        let lower = path.to_ascii_lowercase();
        self.names.contains_key(&lower)
            || self.files.iter().any(|p| p.eq_ignore_ascii_case(path))
            || self.edits.keys().any(|p| p.eq_ignore_ascii_case(path))
            || self
                .binary_entries
                .keys()
                .any(|p| p.eq_ignore_ascii_case(path))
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

    fn select_body(
        &mut self,
        path: &str,
        ordered_selected: &[u64],
        body_stamps: Option<&BTreeMap<u64, Vec<ResolvedStamp>>>,
    ) -> Result<bool, String> {
        let selected: Ids = ordered_selected.iter().copied().collect();
        let xml = source_xml(self.source, path)?;
        let doc = parse(xml)?;
        let root = doc.root_element();
        let base = directory(path);
        let mut remove = Vec::new();
        let mut stripped_extensions = false;
        for node in root.children().filter(Node::is_element) {
            match node.tag_name().name() {
                "CommonData"
                | "Pages"
                | "Annotations"
                | "Attachments"
                | "Outlines"
                | "Bookmarks"
                | "Actions"
                | "Permissions"
                | "VPreferences" => {}
                // 语义标引、厂商扩展及其他非标准节点常引用被裁页面对象 ID，子集化时一并剔除。
                _ => {
                    stripped_extensions = true;
                    remove.push(node.range());
                }
            }
        }

        let mut content = BTreeSet::new();
        let mut resources = BTreeSet::new();
        let mut templates = BTreeMap::new();
        let mut excluded = Ids::new();
        let tree = child(root, "Pages").ok_or("OFD 缺少页面清单")?;
        let page_nodes: Vec<Node<'_, '_>> =
            tree.children().filter(|node| is(*node, "Page")).collect();
        let mut kept_page_slices: BTreeMap<u64, &str> = BTreeMap::new();
        let mut kept_page_paths: BTreeMap<u64, String> = BTreeMap::new();
        for &page in &page_nodes {
            let id = node_id(page)?;
            if selected.contains(&id) {
                let page_path = self.resolve(base, required_attr(page, "BaseLoc")?)?;
                content.insert(page_path.clone());
                kept_page_paths.insert(id, page_path);
                kept_page_slices.insert(id, &xml[page.range()]);
            } else {
                excluded.insert(id);
            }
        }
        let pages_replacement =
            if let (Some(first), Some(last)) = (page_nodes.first(), page_nodes.last()) {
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
                    _ => {
                        stripped_extensions = true;
                        remove.push(item.range());
                    }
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
        if let Some(declared) = child(root, "CommonData")
            .and_then(|data| child(data, "MaxUnitID"))
            .and_then(|limit| limit.text())
            .and_then(|value| value.trim().parse::<u64>().ok())
        {
            max_id = max_id.max(declared);
        }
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

        // 将本 DocBody 所选页上的电子印章外观固化为页面前景层图像对象，并注册独立资源清单。
        let seal_res_filename = if let Some(stamps_map) = body_stamps {
            self.embed_flattened_seals(base, &kept_page_paths, stamps_map, &mut max_id)?
        } else {
            None
        };

        let mut edits: Vec<(Range<usize>, String)> =
            remove.into_iter().map(|range| (range, String::new())).collect();
        if let Some(pages_edit) = pages_replacement {
            edits.push(pages_edit);
        }
        let mut document = replace_ranges(xml, edits);
        if let Some(res_filename) = seal_res_filename {
            document = insert_document_res(&document, &res_filename)?;
        }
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
        self.update(path, document)?;
        Ok(stripped_extensions)
    }

    fn embed_flattened_seals(
        &mut self,
        base: &str,
        kept_page_paths: &BTreeMap<u64, String>,
        stamps_map: &BTreeMap<u64, Vec<ResolvedStamp>>,
        max_id: &mut u64,
    ) -> Result<Option<String>, String> {
        let alloc_id = |current: &mut u64| -> Result<u64, String> {
            *current = current
                .checked_add(1)
                .ok_or_else(|| "OFD 对象 ID 溢出".to_owned())?;
            Ok(*current)
        };

        // 同一 DocBody 内复用完全相同的印章图像字节，避免多页同章重复打包。
        let mut media_entries: Vec<(SealImage, u64, String)> = Vec::new();
        let mut any_embedded = false;

        for (page_id, stamps) in stamps_map {
            let Some(page_path) = kept_page_paths.get(page_id) else {
                continue;
            };
            if stamps.is_empty() {
                continue;
            }
            let current_page_xml = self
                .edits
                .get(page_path)
                .map(|c| c.as_ref().to_owned())
                .ok_or_else(|| format!("OFD 缺少页面内容：{page_path}"))?;
            let prefix = detect_element_prefix(&current_page_xml, "Page")?;
            let layer_id = alloc_id(max_id)?;
            let mut objects_xml = String::new();

            for stamp in stamps {
                let res_id = if let Some((_, existing_id, _)) =
                    media_entries.iter().find(|(img, _, _)| img == &stamp.image)
                {
                    *existing_id
                } else {
                    let res_id = alloc_id(max_id)?;
                    let (filename, full_path) =
                        self.allocate_seal_media_path(base, res_id, stamp.image.extension)?;
                    self.binary_entries
                        .insert(full_path, stamp.image.bytes.clone());
                    media_entries.push((stamp.image.clone(), res_id, filename));
                    res_id
                };

                let obj_id = alloc_id(max_id)?;
                let [bx, by, bw, bh] = stamp.boundary.map(clean_zero);
                if let Some([cx, cy, cw, ch]) = stamp.clip_local {
                    let clip_path_id = alloc_id(max_id)?;
                    let (cx, cy, cx2, cy2) = (
                        clean_zero(cx),
                        clean_zero(cy),
                        clean_zero(cx + cw),
                        clean_zero(cy + ch),
                    );
                    objects_xml.push_str(&format!(
                        "<{prefix}ImageObject ID=\"{obj_id}\" Boundary=\"{bx} {by} {bw} {bh}\" CTM=\"{bw} 0 0 {bh} 0 0\" ResourceID=\"{res_id}\"><{prefix}Clips><{prefix}Clip><{prefix}Area><{prefix}Path ID=\"{clip_path_id}\" Boundary=\"0 0 {bw} {bh}\"><{prefix}AbbreviatedData>M {cx} {cy} L {cx2} {cy} L {cx2} {cy2} L {cx} {cy2} C</{prefix}AbbreviatedData></{prefix}Path></{prefix}Area></{prefix}Clip></{prefix}Clips></{prefix}ImageObject>"
                    ));
                } else {
                    objects_xml.push_str(&format!(
                        "<{prefix}ImageObject ID=\"{obj_id}\" Boundary=\"{bx} {by} {bw} {bh}\" CTM=\"{bw} 0 0 {bh} 0 0\" ResourceID=\"{res_id}\"/>"
                    ));
                }
            }

            let layer_xml = format!(
                "<{prefix}Layer ID=\"{layer_id}\" Type=\"Foreground\">{objects_xml}</{prefix}Layer>"
            );
            let updated_page = append_foreground_layer(&current_page_xml, &prefix, &layer_xml)?;
            self.edits
                .insert(page_path.clone(), Cow::Owned(updated_page));
            any_embedded = true;
        }

        if !any_embedded || media_entries.is_empty() {
            return Ok(None);
        }

        let (res_filename, res_full_path) = self.allocate_seal_res_xml_path(base)?;
        let mut items_xml = String::new();
        for (image, res_id, filename) in &media_entries {
            items_xml.push_str(&format!(
                "<ofd:MultiMedia ID=\"{res_id}\" Type=\"Image\" Format=\"{}\"><ofd:MediaFile>{filename}</ofd:MediaFile></ofd:MultiMedia>",
                image.format
            ));
        }
        let res_xml = format!(
            "<?xml version=\"1.0\" encoding=\"UTF-8\"?><ofd:Res xmlns:ofd=\"http://www.ofdspec.org/2016\" BaseLoc=\"Res\"><ofd:MultiMedias>{items_xml}</ofd:MultiMedias></ofd:Res>"
        );
        self.edits.insert(res_full_path, Cow::Owned(res_xml));
        Ok(Some(res_filename))
    }

    fn allocate_seal_media_path(
        &self,
        base: &str,
        res_id: u64,
        extension: &str,
    ) -> Result<(String, String), String> {
        for suffix in 0..1000u32 {
            let filename = if suffix == 0 {
                format!("FlattenedSeal_{res_id}.{extension}")
            } else {
                format!("FlattenedSeal_{res_id}_{suffix}.{extension}")
            };
            let full_path = normalize(base, &format!("Res/{filename}"))?;
            if !self.path_taken(&full_path) {
                return Ok((filename, full_path));
            }
        }
        Err("无法分配印章图像路径".into())
    }

    fn allocate_seal_res_xml_path(&self, base: &str) -> Result<(String, String), String> {
        for suffix in 0..1000u32 {
            let filename = if suffix == 0 {
                "FlattenedSealsRes.xml".to_owned()
            } else {
                format!("FlattenedSealsRes_{suffix}.xml")
            };
            let full_path = normalize(base, &filename)?;
            if !self.path_taken(&full_path) {
                return Ok((filename, full_path));
            }
        }
        Err("无法分配印章资源清单路径".into())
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
            .filter(|path| !self.edits.contains_key(path) && !self.binary_entries.contains_key(path))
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
        for (path, data) in self.binary_entries {
            result.set_entry(&path, data).map_err(|e| e.to_string())?;
        }
        for (path, xml) in self.edits {
            result
                .set_entry(&path, xml.into_owned().into_bytes())
                .map_err(|e| e.to_string())?;
        }
        Ok(result)
    }
}

fn clean_zero(v: f64) -> f64 {
    if v == 0.0 {
        0.0
    } else {
        v
    }
}

/// 提取元素的命名空间前缀（例如 `<ofd:Page ...>` -> `"ofd:"`，`<Page ...>` -> `""`）。
fn element_prefix(xml: &str, node: Node<'_, '_>) -> String {
    let slice = &xml[node.range()];
    let open = slice.strip_prefix('<').unwrap_or(slice);
    let qname_end = open
        .find(|c: char| c.is_ascii_whitespace() || c == '>' || c == '/')
        .unwrap_or(open.len());
    let qname = &open[..qname_end];
    qname
        .rsplit_once(':')
        .map_or_else(String::new, |(prefix, _)| format!("{prefix}:"))
}

fn detect_element_prefix(xml: &str, expected_root: &str) -> Result<String, String> {
    let doc = parse(xml)?;
    let root = doc.root_element();
    if !is(root, expected_root) {
        return Err(format!("OFD 页面根节点不是 {expected_root}"));
    }
    Ok(element_prefix(xml, root))
}

/// 按 GB/T 33190-2016 `CommonData` 顺序插入 `<DocumentRes>` 引用。
fn insert_document_res(document_xml: &str, res_filename: &str) -> Result<String, String> {
    let parsed = parse(document_xml)?;
    let common = child(parsed.root_element(), "CommonData").ok_or("OFD 缺少 CommonData")?;
    let prefix = element_prefix(document_xml, common);
    let tag = format!("<{prefix}DocumentRes>{res_filename}</{prefix}DocumentRes>");

    let insert_pos = common
        .children()
        .filter(Node::is_element)
        .rfind(|n| {
            matches!(
                n.tag_name().name(),
                "MaxUnitID" | "PageArea" | "PublicRes" | "DocumentRes"
            )
        })
        .map(|n| n.range().end);

    if let Some(pos) = insert_pos {
        let mut updated = document_xml.to_owned();
        updated.insert_str(pos, &tag);
        return Ok(updated);
    }

    insert_child_at_end(document_xml, common, &tag)
}

/// 将前景层插入页面 XML 的 `<Content>` 末尾；若缺少 `<Content>` 则自动补建。
fn append_foreground_layer(
    page_xml: &str,
    prefix: &str,
    layer_xml: &str,
) -> Result<String, String> {
    let parsed = parse(page_xml)?;
    let root = parsed.root_element();
    if let Some(content) = child(root, "Content") {
        insert_child_at_end(page_xml, content, layer_xml)
    } else {
        let content_xml = format!("<{prefix}Content>{layer_xml}</{prefix}Content>");
        insert_child_at_end(page_xml, root, &content_xml)
    }
}

fn insert_child_at_end(xml: &str, element: Node<'_, '_>, child_xml: &str) -> Result<String, String> {
    let range = element.range();
    let slice = &xml[range.clone()];
    if let Some(without_close) = slice.strip_suffix("/>") {
        let open = without_close.strip_prefix('<').unwrap_or(without_close);
        let qname_end = open
            .find(|c: char| c.is_ascii_whitespace() || c == '/')
            .unwrap_or(open.len());
        let qname = &open[..qname_end];
        let mut updated = String::with_capacity(xml.len() + child_xml.len() + qname.len() + 4);
        updated.push_str(&xml[..range.start]);
        updated.push_str(without_close);
        updated.push('>');
        updated.push_str(child_xml);
        updated.push_str("</");
        updated.push_str(qname);
        updated.push('>');
        updated.push_str(&xml[range.end..]);
        return Ok(updated);
    }
    let close_offset = slice
        .rfind("</")
        .ok_or_else(|| format!("无法定位 XML 闭合标签：{}", element.tag_name().name()))?;
    let pos = range.start + close_offset;
    let mut updated = xml.to_owned();
    updated.insert_str(pos, child_xml);
    Ok(updated)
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
    let path = path.trim().replace('\\', "/");
    if path.contains([':', '\0']) {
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

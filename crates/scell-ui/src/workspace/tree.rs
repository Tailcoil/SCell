//! 标签树：连接（终端标签）在顶层，SFTP 标签挂在连接下，文件挂在打开它的标签下，最多三层。
//!
//! `tabs` 按深度优先排列，父标签后面紧跟它的整棵子树，所以按下标切换标签与侧栏上看到的顺序一致。
//! 父标签关闭或移走时，子标签上移一层，不随之关闭。

use gpui_kit::App;
use scell_config::HostId;

use super::Workspace;
use super::tab::{Launch, Tab, TabContent, TabId};

impl Workspace {
    fn parent_index(&self, index: usize) -> Option<usize> {
        self.tab_index(self.tabs.get(index)?.parent?)
    }

    /// 在树中的深度，顶层为 0。
    pub(super) fn depth(&self, index: usize) -> usize {
        let mut depth = 0;
        let mut current = index;
        while let Some(parent) = self.parent_index(current) {
            depth += 1;
            current = parent;
        }
        depth
    }

    /// 子树之后的第一个下标。
    fn subtree_end(&self, index: usize) -> usize {
        let depth = self.depth(index);
        (index + 1..self.tabs.len())
            .find(|&i| self.depth(i) <= depth)
            .unwrap_or(self.tabs.len())
    }

    pub(super) fn has_children(&self, index: usize) -> bool {
        let id = self.tabs[index].id;
        self.tabs.iter().any(|t| t.parent == Some(id))
    }

    /// 子树中除自身外的标签数。
    pub(super) fn descendants(&self, index: usize) -> usize {
        self.subtree_end(index) - index - 1
    }

    /// 某个祖先被折叠了。
    pub(super) fn is_hidden(&self, index: usize) -> bool {
        let mut current = index;
        while let Some(parent) = self.parent_index(current) {
            if self.collapsed_tabs.contains(&self.tabs[parent].id) {
                return true;
            }
            current = parent;
        }
        false
    }

    /// 展开所有祖先，让标签出现在侧栏上。
    pub(super) fn reveal(&mut self, index: usize) {
        let mut current = index;
        while let Some(parent) = self.parent_index(current) {
            self.collapsed_tabs.remove(&self.tabs[parent].id);
            current = parent;
        }
    }

    pub(super) fn toggle_collapsed(&mut self, id: TabId) {
        if !self.collapsed_tabs.remove(&id) {
            self.collapsed_tabs.insert(id);
        }
    }

    /// 放入新标签：有父标签时作为它的最后一个子标签，否则排在最后。返回下标。
    pub(super) fn insert_tab(&mut self, mut tab: Tab, parent: Option<TabId>) -> usize {
        let at = match parent.and_then(|p| self.tab_index(p)) {
            Some(parent_index) => {
                tab.parent = parent;
                self.subtree_end(parent_index)
            }
            None => {
                tab.parent = None;
                self.tabs.len()
            }
        };
        self.tabs.insert(at, tab);
        if at <= self.active && self.active < self.tabs.len() - 1 {
            self.active += 1;
        }
        at
    }

    /// 取出标签，它的子标签上移一层。不调整 `active`，由调用方处理。
    pub(super) fn detach_tab(&mut self, index: usize) -> Tab {
        let tab = self.tabs.remove(index);
        for child in self.tabs.iter_mut().filter(|t| t.parent == Some(tab.id)) {
            child.parent = tab.parent;
        }
        self.collapsed_tabs.remove(&tab.id);
        let mut tab = tab;
        tab.parent = None;
        tab
    }

    /// 新打开的标签挂在哪：当前标签是终端或 SFTP 时挂在它下面，是文件时与它同级。
    pub(super) fn parent_for_new(&self) -> Option<TabId> {
        let tab = self.tabs.get(self.active)?;
        match tab.content {
            TabContent::Terminals(_) | TabContent::Sftp(_) => Some(tab.id),
            TabContent::File(_) => tab.parent,
            TabContent::Settings(_) => None,
        }
    }

    /// 连到 `host` 的第一个终端标签，SFTP 标签挂在它下面。
    pub(super) fn host_connection(&self, host: &HostId) -> Option<TabId> {
        self.tabs
            .iter()
            .find(|t| {
                t.parent.is_none()
                    && t.terminals().is_some_and(|terms| {
                        terms
                            .panes
                            .iter()
                            .any(|p| matches!(&p.launch, Launch::Ssh { host: h, .. } if h == host))
                    })
            })
            .map(|t| t.id)
    }

    /// 恢复布局后，把顶层的 SFTP 标签挂到同主机的连接下。
    pub(super) fn adopt_sftp_tabs(&mut self, cx: &App) {
        let orphans: Vec<(TabId, HostId)> = self
            .tabs
            .iter()
            .filter(|t| t.parent.is_none())
            .filter_map(|t| match &t.content {
                TabContent::Sftp(s) => Some((t.id, s.view.read(cx).host().clone())),
                _ => None,
            })
            .collect();
        let active = self.tabs.get(self.active).map(|t| t.id);
        for (id, host) in orphans {
            let (Some(parent), Some(index)) = (self.host_connection(&host), self.tab_index(id))
            else {
                continue;
            };
            let tab = self.detach_tab(index);
            self.insert_tab(tab, Some(parent));
        }
        if let Some(index) = active.and_then(|id| self.tab_index(id)) {
            self.active = index;
        }
    }

    /// 拖动排序：只在同级之间移动，整棵子树一起移动。向下拖放到目标子树之后，向上拖放到目标之前。
    pub(super) fn move_subtree(&mut self, dragged: TabId, target: TabId) -> bool {
        let (Some(from), Some(to)) = (self.tab_index(dragged), self.tab_index(target)) else {
            return false;
        };
        if from == to || self.tabs[from].parent != self.tabs[to].parent {
            return false;
        }
        let active = self.tabs.get(self.active).map(|t| t.id);
        let down = from < to;
        let end = self.subtree_end(from);
        let block: Vec<Tab> = self.tabs.drain(from..end).collect();
        let Some(to) = self.tab_index(target) else {
            return false;
        };
        let at = if down { self.subtree_end(to) } else { to };
        self.tabs.splice(at..at, block);
        if let Some(index) = active.and_then(|id| self.tab_index(id)) {
            self.active = index;
        }
        true
    }
}

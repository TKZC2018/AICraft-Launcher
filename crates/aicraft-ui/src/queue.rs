//! 下载队列：让好几个文件一起下。
//!
//! 早先底部那张卡片只跟一个后台任务走（`App::busy` 加一条 `mpsc`），
//! 一次只能下一个文件：玩家在详情页点第二个模组，下载键是灰的，得等第一个
//! 下完。这里把「下什么」和「谁在下」拆开 —— 每份文件是一条 [`Job`]，自己带
//! 一个通道和一个取消令牌，[`Queue::pump`] 每帧按上限放几个出去跑。
//!
//! 为什么不复用 `App::spawn_task`：那条路会把全局 `busy` 点亮，而 `busy` 的
//! 意思是「整台机器在忙」—— 点亮之后详情页的下载键全灰，正好把这次要解决的
//! 事又挡回去了。

use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::time::Instant;

use aicraft_core::cancel::CancelToken;
use aicraft_core::modrinth::{ModFile, ProjectKind, Watcher};

/// 同时跑几个。
///
/// 三个是折中：再多，一条宽带的带宽被摊薄，每个都慢得像卡住；再少，
/// 排在后面的要干等。超出的自动排队，不会丢。
pub const MAX_RUNNING: usize = 3;

/// 卡片上最多摊开几行，其余折成一句「还有 N 个」。
pub const VISIBLE_ROWS: usize = 4;

/// 下载线程往主线程回的两句话。
enum JobMsg {
    /// 累计已下多少字节（不是增量）。
    Bytes(u64),
    /// 这一份跑完了：Ok 是落到盘上的路径，Err 是给人看的一句话。
    Done(Result<PathBuf, String>),
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum JobState {
    /// 收下了，还没轮到。
    Waiting,
    /// 正在下。
    Running,
    /// 下完并放到位了。
    Done,
    /// 失败了（网络、校验、落盘）。
    Failed,
    /// 玩家自己叫停的。
    Cancelled,
}

impl JobState {
    pub fn finished(self) -> bool {
        matches!(
            self,
            JobState::Done | JobState::Failed | JobState::Cancelled
        )
    }
}

/// 队列里的一份文件。
pub struct Job {
    /// 卡片上按 id 认行：取消时只认这个数，不认名字（同名文件可以进两次队）。
    pub id: u64,
    pub kind: ProjectKind,
    pub file: ModFile,
    /// 装进哪个实例；整合包不需要，留 None。
    pub target: Option<String>,
    /// 数据包要进哪个存档。
    pub world: Option<String>,
    /// 落盘时加在文件名前面的中文名，只有模组才有。
    pub chinese: Option<String>,
    /// 落点上已经有同名文件，玩家确认了要换掉它。
    ///
    /// 这个标志一路传到核心的下载器：它会让「已经有了就跳过」那条近路
    /// 失效，真的把盘上那份重新写一遍。
    pub replace: bool,
    /// 换掉之后该删掉的旧文件（新文件叫另一个名字时才有）。
    pub obsolete: Option<PathBuf>,
    pub state: JobState,
    pub got: u64,
    pub speed: f64,
    /// 玩家点过取消了，等下载器自己收手。
    pub cancelling: bool,
    pub error: Option<String>,
    pub dest: Option<PathBuf>,
    /// 速度取样：上次是什么时候、那时候下了多少。
    tick_at: Option<Instant>,
    tick_bytes: u64,
    cancel: CancelToken,
    rx: Option<Receiver<JobMsg>>,
}

impl Job {
    /// 这一份有多大。Modrinth 的老条目偶尔不给 size。
    pub fn total(&self) -> Option<u64> {
        self.file.size.filter(|goal| *goal > 0)
    }

    /// 进度。没有总量时返回 None，界面画不确定条。
    pub fn frac(&self) -> Option<f32> {
        let goal = self.total()?;
        Some((self.got as f32 / goal as f32).clamp(0.0, 1.0))
    }

    /// 卡片上那一行左边写什么：「模组 carpet-org-addition-….jar」。
    pub fn label(&self) -> String {
        format!("{} {}", self.kind.unit(), self.file.filename)
    }

    /// 跑着的时候右上的速度；没在跑或太慢就是空的。
    pub fn speed_text(&self) -> String {
        if self.speed >= 1.0 {
            format!("{}/s", crate::human_size(self.speed))
        } else {
            String::new()
        }
    }

    /// 这一行右边那句说明。
    fn detail(&self) -> String {
        match self.state {
            JobState::Waiting => "排队中".to_string(),
            JobState::Running => {
                if self.cancelling {
                    return "正在停止…".to_string();
                }
                match self.total() {
                    Some(goal) => format!(
                        "{} / {}（{:.0}%）",
                        crate::human_size(self.got as f64),
                        crate::human_size(goal as f64),
                        self.frac().unwrap_or(0.0) * 100.0
                    ),
                    None => format!("已下载 {}", crate::human_size(self.got as f64)),
                }
            }
            JobState::Done => "已安装".to_string(),
            JobState::Cancelled => "已取消".to_string(),
            JobState::Failed => self.error.clone().unwrap_or_else(|| "下载失败".to_string()),
        }
    }
}

/// 卡片要画的一行。界面拿它排版，不去碰 [`Job`] 本身。
pub struct RowView {
    pub id: u64,
    pub label: String,
    pub state: JobState,
    pub frac: Option<f32>,
    pub detail: String,
    pub speed: String,
    pub cancelling: bool,
}

/// 一份想排进队列的文件：要下什么、装到哪儿、要不要盖掉旧的。
///
/// 摊成六个参数时调用处是一串 `None`，读的人得回头数位置才知道哪个是存档、
/// 哪个是中文名。收成一个结构体，顺带让「替换」这个开关自己带着名字出现。
pub struct Request {
    pub file: ModFile,
    pub kind: ProjectKind,
    /// 装进哪个实例；整合包不需要，留 None。
    pub target: Option<String>,
    /// 数据包要进哪个存档。
    pub world: Option<String>,
    /// 落盘时加在文件名前面的中文名，只有模组才有。
    pub chinese: Option<String>,
    /// 落点上已经有同名文件，玩家确认了要换掉它。
    pub replace: bool,
    /// 盘上那份旧文件的完整路径。
    ///
    /// 只有「换掉的那一份和新下载的不叫同一个名字」时才用得上：比如旧的是
    /// `[钠]sodium.jar`，这次认不出中文名，落点就成了 `sodium.jar`。新文件
    /// 落地之后再把旧的删掉 —— 先删的话，下载一失败玩家就白丢一个模组。
    pub obsolete: Option<PathBuf>,
}

impl Request {
    /// 一份普通的下载：不用替换。
    pub fn new(file: ModFile, kind: ProjectKind) -> Self {
        Self {
            file,
            kind,
            target: None,
            world: None,
            chinese: None,
            replace: false,
            obsolete: None,
        }
    }

    pub fn into_instance(mut self, instance: &str) -> Self {
        self.target = Some(instance.to_string());
        self
    }

    pub fn into_world(mut self, world: &str) -> Self {
        self.world = Some(world.to_string());
        self
    }

    pub fn titled(mut self, chinese: Option<String>) -> Self {
        self.chinese = chinese;
        self
    }

    /// 换掉盘上这一份：`replace` 打开，并记下它原来叫什么。
    pub fn replacing_file(mut self, path: &Path) -> Self {
        self.replace = true;
        self.obsolete = Some(path.to_path_buf());
        self
    }
}

/// 一批排队中的下载。
pub struct Queue {
    jobs: Vec<Job>,
    next_id: u64,
    /// 卡片收起来了没有。收起来只剩左下角一枚小按钮。
    pub collapsed: bool,
}

impl Default for Queue {
    fn default() -> Self {
        Self::new()
    }
}

impl Queue {
    pub fn new() -> Self {
        Self {
            jobs: Vec::new(),
            next_id: 1,
            collapsed: false,
        }
    }

    #[cfg(test)]
    pub fn jobs(&self) -> &[Job] {
        &self.jobs
    }

    /// 一条都没了。卡片靠它决定要不要画。
    pub fn is_empty(&self) -> bool {
        self.jobs.is_empty()
    }

    /// 还在等着或正在下的（不算已完成的）。
    pub fn active(&self) -> usize {
        self.jobs.iter().filter(|job| !job.state.finished()).count()
    }

    pub fn running(&self) -> usize {
        self.jobs
            .iter()
            .filter(|job| job.state == JobState::Running)
            .count()
    }

    pub fn waiting(&self) -> usize {
        self.jobs
            .iter()
            .filter(|job| job.state == JobState::Waiting)
            .count()
    }

    /// 已经结束的（装好了 / 失败 / 取消），等玩家点「清掉」或下一份进来时清。
    pub fn finished(&self) -> usize {
        self.jobs.iter().filter(|job| job.state.finished()).count()
    }

    /// 还有活要干（含排队）。界面靠它决定要不要一直重绘。
    pub fn is_busy(&self) -> bool {
        self.active() > 0
    }

    /// 同一个文件已经在队里了（还没失败/取消）。
    ///
    /// 按 url 认，不按文件名：同一个 jar 换个名字还是同一份东西，
    /// 而不同版本的同名文件 url 是不一样的。
    pub fn holds(&self, file: &ModFile) -> bool {
        self.jobs.iter().any(|job| {
            job.file.url == file.url && !matches!(job.state, JobState::Failed | JobState::Cancelled)
        })
    }

    /// 把队里跟这份文件同一个 url 的都撤掉。
    ///
    /// 只在「替换」时用：同一个 jar 已经在下或者排队，再收一份新的会让两条
    /// 线程写同一个 `.part`。撤的时候不跟线程讲道理，直接置取消。
    fn drop_holds(&mut self, file: &ModFile) {
        let ids: Vec<u64> = self
            .jobs
            .iter()
            .filter(|job| job.file.url == file.url && !job.state.finished())
            .map(|job| job.id)
            .collect();
        for id in ids {
            self.cancel(id);
        }
    }

    /// 收下一份文件。
    ///
    /// 返回 Err 时带一句能直接摆给玩家看的话（已经在队里了之类）。
    pub fn push(&mut self, want: Request) -> Result<u64, String> {
        // 替换是例外：盘上那份要换掉，队里那一条也就没意义了 —— 先把旧的
        // 踢掉再收新的。不踢的话两条线程会去抢同一个 `.part.lock`，
        // 后到的那条直接报「正被另一个下载写入」。
        if want.replace {
            self.drop_holds(&want.file);
        } else if self.holds(&want.file) {
            return Err("该文件已在下载队列中".to_string());
        }
        let Request {
            file,
            kind,
            target,
            world,
            chinese,
            replace,
            obsolete,
        } = want;
        let id = self.next_id;
        self.next_id += 1;
        self.jobs.push(Job {
            id,
            kind,
            file,
            target,
            world,
            chinese,
            replace,
            obsolete,
            state: JobState::Waiting,
            got: 0,
            speed: 0.0,
            cancelling: false,
            error: None,
            dest: None,
            tick_at: None,
            tick_bytes: 0,
            cancel: CancelToken::new(),
            rx: None,
        });
        // 收起来的时候新任务进来，把卡片重新摊开 —— 玩家点了下载却什么都没
        // 发生，比卡片挡住半屏更难受。
        self.collapsed = false;
        Ok(id)
    }

    /// 按上限放几个出去跑。每帧调一次。
    pub fn pump(&mut self, game_dir: &Path, staging: &Path) {
        let mut running = self.running();
        let mut index = 0;
        while running < MAX_RUNNING && index < self.jobs.len() {
            if self.jobs[index].state == JobState::Waiting {
                Self::spawn(&mut self.jobs[index], game_dir, staging);
                running += 1;
            }
            index += 1;
        }
    }

    /// 起一个线程去下这一份。
    fn spawn(job: &mut Job, game_dir: &Path, staging: &Path) {
        let (tx, rx) = mpsc::channel();
        job.rx = Some(rx);
        job.state = JobState::Running;
        job.speed = 0.0;
        job.tick_at = None;
        job.tick_bytes = 0;

        let cancel = job.cancel.clone();
        let file = job.file.clone();
        let kind = job.kind;
        let target = job.target.clone();
        let world = job.world.clone();
        let chinese = job.chinese.clone();
        let replace = job.replace;
        let game_dir = game_dir.to_path_buf();
        let staging = staging.to_path_buf();

        std::thread::spawn(move || {
            let tx_bytes = tx.clone();
            let report = move |bytes: u64| {
                let _ = tx_bytes.send(JobMsg::Bytes(bytes));
            };
            let watcher = Watcher {
                on_bytes: Some(&report),
                cancel: Some(&cancel),
                replace,
            };
            let result = match kind {
                ProjectKind::Modpack => {
                    aicraft_core::modrinth::download_pack(&staging, &file, watcher)
                }
                ProjectKind::Datapack => match (target.as_deref(), world.as_deref()) {
                    (Some(target), Some(world)) => aicraft_core::modrinth::install_datapack(
                        &game_dir, target, world, &file, watcher,
                    ),
                    _ => Err("尚未选择存档，无法确定数据包的安装位置".to_string()),
                },
                _ => match target.as_deref() {
                    Some(target) => aicraft_core::modrinth::install_file(
                        &game_dir,
                        target,
                        kind,
                        &file,
                        chinese.as_deref(),
                        watcher,
                    ),
                    None => Err("尚无可用的实例，请先安装游戏版本".to_string()),
                },
            };
            let _ = tx.send(JobMsg::Done(result));
        });
    }

    /// 收一遍线程回来的话。返回要写进日志的几行（第二项是「顺利吗」）。
    pub fn poll(&mut self) -> Vec<(String, bool)> {
        let mut lines = Vec::new();
        for job in &mut self.jobs {
            let Some(rx) = job.rx.take() else { continue };
            let mut done: Option<Result<PathBuf, String>> = None;
            loop {
                match rx.try_recv() {
                    Ok(JobMsg::Bytes(bytes)) => Self::note_bytes(job, bytes),
                    Ok(JobMsg::Done(result)) => {
                        done = Some(result);
                        break;
                    }
                    Err(TryRecvError::Empty) => break,
                    Err(TryRecvError::Disconnected) => {
                        done = Some(Err("下载线程意外终止".to_string()));
                        break;
                    }
                }
            }
            match done {
                None => job.rx = Some(rx),
                Some(Ok(dest)) => {
                    job.speed = 0.0;
                    job.state = JobState::Done;
                    job.got = job.total().unwrap_or(job.got);
                    // 新的已经落地了，才轮到删旧的：反过来做的话，下载一失败
                    // 玩家就白丢一个模组。删不掉也不算错 —— 可能被游戏占着。
                    if let Some(old) = job.obsolete.take()
                        && old != dest
                    {
                        match std::fs::remove_file(&old) {
                            Ok(()) => lines.push((
                                format!("替换完成，旧的那份 {} 已经删掉", name_of(&old)),
                                true,
                            )),
                            Err(error) => lines
                                .push((format!("旧文件 {} 删除失败：{}", name_of(&old), error), false)),
                        }
                    }
                    lines.push((format!("{} 安装完成：{}", job.label(), dest.display()), true));
                    job.dest = Some(dest);
                }
                Some(Err(error)) => {
                    job.speed = 0.0;
                    if job.cancelling {
                        job.state = JobState::Cancelled;
                        lines.push((format!("{} 已取消", job.label()), true));
                    } else {
                        job.state = JobState::Failed;
                        job.error = Some(error.clone());
                        lines.push((format!("{} 没下成：{}", job.label(), error), false));
                    }
                }
            }
        }
        lines
    }

    /// 记一笔进度，顺便算速度。
    ///
    /// 速度只能自己算：核心只报累计字节。取样间隔太短数字会抖得没法看，
    /// 所以至少隔 0.25 秒才更新一次，并且做一点平滑。
    fn note_bytes(job: &mut Job, bytes: u64) {
        job.got = job.got.max(bytes);
        let now = Instant::now();
        match (job.tick_at, job.tick_bytes) {
            (Some(at), sample) => {
                let secs = now.duration_since(at).as_secs_f64();
                let delta = job.got.saturating_sub(sample);
                if secs >= 0.25 && delta > 0 {
                    let instant = delta as f64 / secs;
                    job.speed = if job.speed > 0.0 {
                        job.speed * 0.6 + instant * 0.4
                    } else {
                        instant
                    };
                    job.tick_at = Some(now);
                    job.tick_bytes = job.got;
                }
            }
            _ => {
                job.tick_at = Some(now);
                job.tick_bytes = job.got;
            }
        }
    }

    /// 叫停一份。已经结束的忽略。
    pub fn cancel(&mut self, id: u64) {
        let Some(job) = self.jobs.iter_mut().find(|job| job.id == id) else {
            return;
        };
        if job.state.finished() {
            return;
        }
        if job.state == JobState::Waiting {
            // 还没轮到，直接踢出去，不用等线程。
            job.state = JobState::Cancelled;
            return;
        }
        job.cancelling = true;
        job.cancel.cancel();
    }

    /// 全部叫停。测试收摊用；界面上没有「全取消」这个动作。
    #[cfg(test)]
    pub fn cancel_all(&mut self) {
        let ids: Vec<u64> = self
            .jobs
            .iter()
            .filter(|job| !job.state.finished())
            .map(|job| job.id)
            .collect();
        for id in ids {
            self.cancel(id);
        }
    }

    /// 清掉已经结束的那些行。
    pub fn clear_finished(&mut self) {
        self.jobs.retain(|job| !job.state.finished());
    }

    /// 拿一份下好的整合包交给导入流程。
    ///
    /// 一次只交一份：导入本身要玩家确认实例名，排队交接会把人搞晕。
    /// 交出去之后这一行就从队列里撤掉。
    pub fn take_next_pack(&mut self) -> Option<PathBuf> {
        let index = self
            .jobs
            .iter()
            .position(|job| job.state == JobState::Done && job.kind == ProjectKind::Modpack)?;
        let job = self.jobs.remove(index);
        job.dest
    }

    /// 卡片要画的那几行：正在下的排前面，排队的其次，结束的垫底。
    ///
    /// 返回摊开的那几行和「还有几个没摊开」。
    pub fn views(&self, limit: usize) -> (Vec<RowView>, usize) {
        let mut order: Vec<&Job> = self.jobs.iter().collect();
        order.sort_by_key(|job| match job.state {
            JobState::Running => 0,
            JobState::Waiting => 1,
            _ => 2,
        });
        let rows: Vec<RowView> = order
            .iter()
            .take(limit)
            .map(|job| RowView {
                id: job.id,
                label: job.label(),
                state: job.state,
                frac: job.frac(),
                detail: job.detail(),
                speed: job.speed_text(),
                cancelling: job.cancelling,
            })
            .collect();
        let rest = order.len().saturating_sub(rows.len());
        (rows, rest)
    }

    /// 整队的总进度，给小按钮上那个百分比用。
    pub fn overall_frac(&self) -> Option<f32> {
        let mut got = 0u64;
        let mut goal = 0u64;
        for job in self.jobs.iter().filter(|job| !job.state.finished()) {
            let Some(total) = job.total() else { continue };
            got += job.got.min(total);
            goal += total;
        }
        if goal == 0 {
            return None;
        }
        Some((got as f32 / goal as f32).clamp(0.0, 1.0))
    }

    /// 整队的总速度。
    pub fn overall_speed(&self) -> f64 {
        self.jobs
            .iter()
            .filter(|job| job.state == JobState::Running)
            .map(|job| job.speed)
            .sum()
    }

    /// 调试用：摆几个假的下来（`AICRAFT_QUEUE=<几个>`），不开真线程。
    ///
    /// 这台机器点不动鼠标，卡片长什么样只能靠它摆出来截。
    pub fn demo(&mut self, count: usize) {
        let names = [
            (
                "sodium-fabric-0.6.13+mc26.3.jar",
                3_402_112u64,
                1_410_000u64,
            ),
            ("iris-fabric-1.9.4+mc26.3.jar", 9_814_016, 3_204_000),
            (
                "carpet-org-addition-mc26.3.x-v1.46.0-2609161136.jar",
                2_097_152,
                844_000,
            ),
            ("fabric-api-0.162.0+26.3.jar", 2_401_024, 0),
            ("modmenu-17.0.0.jar", 1_048_576, 0),
        ];
        for (index, (name, size, got)) in names.iter().take(count).enumerate() {
            let id = self.next_id;
            self.next_id += 1;
            self.jobs.push(Job {
                id,
                kind: ProjectKind::Mod,
                file: ModFile {
                    version_number: "demo".to_string(),
                    url: format!("demo://{index}"),
                    filename: (*name).to_string(),
                    sha1: None,
                    size: Some(*size),
                },
                target: Some("1.20.1-Fabric".to_string()),
                world: None,
                chinese: None,
                replace: false,
                obsolete: None,
                state: if *got > 0 {
                    JobState::Running
                } else {
                    JobState::Waiting
                },
                got: *got,
                speed: if *got > 0 { 1.8 * 1024.0 * 1024.0 } else { 0.0 },
                cancelling: false,
                error: None,
                dest: None,
                tick_at: None,
                tick_bytes: 0,
                cancel: CancelToken::new(),
                rx: None,
            });
        }
        if count > 0 {
            self.collapsed = false;
        }
    }
}

/// 日志里认文件用的名字：只留文件名，路径太长会占满一行。
fn name_of(path: &Path) -> String {
    path.file_name()
        .and_then(|name| name.to_str())
        .unwrap_or_default()
        .to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn file(name: &str, size: Option<u64>) -> ModFile {
        ModFile {
            version_number: "1.0".to_string(),
            url: format!("https://example.invalid/{name}"),
            filename: name.to_string(),
            sha1: None,
            size,
        }
    }

    /// 排一份普通的模组：装进 "i"。
    fn want(name: &str) -> Request {
        Request::new(file(name, Some(10)), ProjectKind::Mod).into_instance("i")
    }

    #[test]
    fn the_same_file_is_not_queued_twice() {
        // 同一个 jar 连点两下不该排两条：第二条要么白下一遍，要么两条线程
        // 抢同一个 .part，最后都算失败。
        let mut queue = Queue::new();
        assert!(queue.push(want("a.jar")).is_ok());
        let again = queue.push(want("a.jar"));
        assert!(again.is_err(), "同一份文件不该进两次队");
        assert_eq!(queue.jobs().len(), 1);
    }

    #[test]
    fn a_different_file_gets_its_own_row() {
        let mut queue = Queue::new();
        queue.push(want("a.jar")).unwrap();
        queue.push(want("b.jar")).unwrap();
        assert_eq!(queue.active(), 2);
        assert_eq!(queue.waiting(), 2);
    }

    #[test]
    fn only_three_run_at_a_time_and_the_rest_wait() {
        // 上限之外的那些必须留在 Waiting：全放出去等于没排队。
        let mut queue = Queue::new();
        for index in 0..5 {
            queue.push(want(&format!("{index}.jar"))).unwrap();
        }
        let dir = std::env::temp_dir();
        // 这里只数状态，不真的去下：spawn 会连不上网，但状态已经翻过去了。
        queue.pump(&dir, &dir);
        assert_eq!(queue.running(), MAX_RUNNING);
        assert_eq!(queue.waiting(), 2);
        // 收摊：别让那几个线程在测试结束后还往下跑。
        queue.cancel_all();
    }

    #[test]
    fn cancelling_a_queued_job_does_not_wait_for_a_thread() {
        // 还没轮到的那份没有线程可等，点取消要当场变成「已取消」。
        let mut queue = Queue::new();
        let id = queue.push(want("a.jar")).unwrap();
        queue.cancel(id);
        assert_eq!(queue.jobs()[0].state, JobState::Cancelled);
        assert_eq!(queue.active(), 0);
    }

    #[test]
    fn a_cancelled_file_can_be_queued_again() {
        // 取消之后同一个文件要能重新排进来，否则玩家只能重启启动器。
        let mut queue = Queue::new();
        let id = queue.push(want("a.jar")).unwrap();
        queue.cancel(id);
        assert!(queue.push(want("a.jar")).is_ok());
    }

    #[test]
    fn replacing_takes_over_the_job_already_queued() {
        // 盘上那份要换掉的时候，队里旧的那一条也作废了：两条线程写同一个
        // `.part` 的话，后到的那条会直接报「正被另一个下载写入」。
        let mut queue = Queue::new();
        queue.push(want("a.jar")).unwrap();
        queue
            .push(want("a.jar").replacing_file(Path::new("a.jar")))
            .expect("替换该收下");
        assert_eq!(queue.active(), 1, "旧的那条要被撤掉，只留新的");
        let live = queue
            .jobs()
            .iter()
            .find(|job| !job.state.finished())
            .expect("还有一条在排");
        assert!(live.replace, "新的那条要带着替换标志下去");
    }

    #[test]
    fn replacing_a_differently_named_file_remembers_what_to_delete() {
        // 旧的那份叫 `[钠]sodium.jar`，这次落点叫 `sodium.jar`：两个名字都在盘上
        // 的话，游戏会同时读到两个 sodium。成功之后得把旧的那份收掉。
        let dir = aicraft_core::testutil::fresh_dir("queue-obsolete");
        let old = dir.join("[钠]sodium.jar");
        std::fs::write(&old, b"old").unwrap();
        let mut queue = Queue::new();
        queue.push(want("a.jar").replacing_file(&old)).unwrap();
        let job = &queue.jobs()[0];
        assert!(job.replace, "要带着替换标志下去");
        assert_eq!(
            job.obsolete.as_deref(),
            Some(old.as_path()),
            "旧的路径要记住"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_card_shows_the_running_ones_first() {
        let mut queue = Queue::new();
        queue.demo(3);
        let (rows, rest) = queue.views(2);
        assert_eq!(rows.len(), 2);
        assert_eq!(rest, 1);
        assert_eq!(rows[0].state, JobState::Running, "正在下的排最前面");
    }

    #[test]
    fn the_overall_percentage_covers_every_active_file() {
        // 小按钮上的百分比是整队的：三个各下一半，加起来也是一半。
        let mut queue = Queue::new();
        queue.demo(2);
        let frac = queue.overall_frac().expect("两份都有总量");
        let expected = (1_410_000.0 + 3_204_000.0) / (3_402_112.0 + 9_814_016.0);
        assert!(
            (frac - expected).abs() < 0.001,
            "实际 {frac}，期望 {expected}"
        );
    }
}

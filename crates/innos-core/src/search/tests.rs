use std::{fs, path::PathBuf, time::SystemTime};

use super::*;

struct Home {
    dir: PathBuf,
    files: Files,
    index: Arc<Index>,
}

impl Home {
    async fn new(paths: &[&str]) -> Self {
        let dir = std::env::temp_dir().join(format!("innos-search-{}", uuid::Uuid::new_v4().simple()));
        let home = dir.join("home");
        fs::create_dir_all(&home).unwrap();
        // SAFETY: these only read the process credentials.
        let (uid, gid) = unsafe { (libc::geteuid(), libc::getegid()) };
        let index = Search::new(&dir).of("ada").await.unwrap();
        let this = Self { files: Files::looking(home, uid, gid), dir, index };
        for path in paths {
            this.write(path);
        }
        this.check().await;
        this
    }

    fn at(&self, path: &str) -> PathBuf {
        self.dir.join("home").join(path)
    }

    fn write(&self, path: &str) {
        let at = self.at(path);
        fs::create_dir_all(at.parent().unwrap()).unwrap();
        fs::write(at, "").unwrap();
    }

    fn age(&self, folder: &str) {
        let long_ago = SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_000);
        fs::File::open(self.at(folder)).unwrap().set_modified(long_ago).unwrap();
    }

    async fn check(&self) {
        self.index.check(&self.files).await.unwrap();
    }

    async fn find(&self, query: &str) -> Vec<String> {
        self.index.find(&self.files, query, 10).await.unwrap().into_iter().map(|f| f.path).collect()
    }
}

impl Drop for Home {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.dir);
    }
}

#[tokio::test]
async fn finds_files_by_any_word_in_their_name() {
    let home = Home::new(&[
        "Documents/Taxes/2024 return.pdf",
        "Documents/MyReportFinal.odt",
        "Pictures/Café/été.jpg",
        "Documents/東京の写真.png",
        "report.txt",
    ])
    .await;
    assert_eq!(home.find("report").await, ["~/report.txt", "~/Documents/MyReportFinal.odt"]);
    assert_eq!(home.find("ret").await, ["~/Documents/Taxes/2024 return.pdf"]);
    assert_eq!(home.find("taxes 2024").await, ["~/Documents/Taxes/2024 return.pdf"]);
    assert_eq!(home.find("taxes").await, ["~/Documents/Taxes"]);
    assert_eq!(home.find("ete").await, ["~/Pictures/Café/été.jpg"]);
    assert_eq!(home.find("写真").await, ["~/Documents/東京の写真.png"]);
    assert!(home.find("\" OR name : *").await.is_empty());
    assert!(home.find("r").await.is_empty());
}

#[tokio::test]
async fn leaves_out_hidden_files_and_caches() {
    let home = Home::new(&[
        ".ssh/secret-key",
        "code/node_modules/secret-lib/index.js",
        "code/target/CACHEDIR.TAG",
        "code/target/secret-build",
        "code/secret-notes.md",
    ])
    .await;
    assert_eq!(home.find("secret").await, ["~/code/secret-notes.md"]);
}

#[tokio::test]
async fn follows_what_changes() {
    let home = Home::new(&["old/plan.txt", "keep/plan-b.txt"]).await;
    fs::rename(home.at("old"), home.at("new")).unwrap();
    assert_eq!(home.find("plan").await, ["~/keep/plan-b.txt"]);
    home.write("keep/deep/plan-c.txt");
    fs::remove_file(home.at("keep/plan-b.txt")).unwrap();
    home.check().await;
    let mut found = home.find("plan").await;
    found.sort();
    assert_eq!(found, ["~/keep/deep/plan-c.txt", "~/new/plan.txt"]);
    let words: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM words WHERE words MATCH 'plan*'")
        .fetch_one(&home.index.pool)
        .await
        .unwrap();
    assert_eq!(words, 2);
}

#[tokio::test]
async fn only_reads_folders_that_changed() {
    let home = Home::new(&["a/one.txt", "b/two.txt"]).await;
    for folder in ["a", "b", ""] {
        home.age(folder);
    }
    home.check().await;
    home.write("a/unseen.txt");
    home.age("a");
    home.write("b/seen.txt");
    home.check().await;
    assert!(home.find("unseen").await.is_empty());
    assert_eq!(home.find("seen").await, ["~/b/seen.txt"]);
}

#[tokio::test]
async fn turning_files_off_empties_the_index() {
    let home = Home::new(&["plan.txt"]).await;
    assert!(home.index.ready().await.unwrap());
    home.index.set_files(false).await.unwrap();
    home.check().await;
    let kept: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM files").fetch_one(&home.index.pool).await.unwrap();
    assert_eq!(kept, 1);
    assert!(home.find("plan").await.is_empty());
    home.index.set_files(true).await.unwrap();
    home.check().await;
    assert_eq!(home.find("plan").await, ["~/plan.txt"]);
}

fn note(id: &str, title: &str, text: &str, modified: i64) -> Item {
    Item {
        id: id.into(),
        title: title.into(),
        detail: Some("A note".into()),
        text: Some(text.into()),
        route: format!("/note/{id}"),
        modified,
        ..Default::default()
    }
}

async fn items(index: &Index, app: &str, query: &str) -> Vec<(String, String)> {
    let found = index.find_items(app, query, 10).await.unwrap();
    found.into_iter().map(|f| (f.title, f.detail.unwrap_or_default())).collect()
}

fn pair(title: &str, detail: &str) -> (String, String) {
    (title.into(), detail.into())
}

#[tokio::test]
async fn finds_what_apps_added_by_title_and_then_by_text() {
    let home = Home::new(&[]).await;
    let index = &home.index;
    let notes = vec![
        note("1", "Groceries", "# Groceries\n- soup\n- Oat milk, two cartons", 1),
        note("2", "Milk prices", "They went up", 2),
        note("3", "写真", "東京の写真", 3),
    ];
    index.add("notes", notes).await.unwrap();
    assert_eq!(
        items(index, "notes", "milk").await,
        [pair("Milk prices", "A note"), pair("Groceries", "Oat milk, two cartons")]
    );
    assert_eq!(items(index, "notes", "groceries soup").await, [pair("Groceries", "Groceries")]);
    assert_eq!(items(index, "notes", "東京").await, [pair("写真", "東京の写真")]);
    assert!(items(index, "other", "milk").await.is_empty());
    assert!(items(index, "notes", "\" OR text : *").await.is_empty());

    index.add("notes", vec![note("1", "Shopping", "Bread", 4)]).await.unwrap();
    assert_eq!(items(index, "notes", "milk").await, [pair("Milk prices", "A note")]);
    assert_eq!(items(index, "notes", "shop").await, [pair("Shopping", "A note")]);
    index.remove("notes", &["1".into(), "missing".into()]).await.unwrap();
    assert!(items(index, "notes", "shop").await.is_empty());
    assert_eq!(index.added("notes").await.unwrap().len(), 2);
}

#[tokio::test]
async fn refuses_items_that_open_nowhere() {
    let home = Home::new(&[]).await;
    for bad in [
        Item { route: "https://example.com".into(), ..note("1", "Title", "", 1) },
        note("", "Title", "", 1),
        note("1", " ", "", 1),
    ] {
        assert!(home.index.add("notes", vec![note("2", "Good", "", 1), bad]).await.is_err());
    }
    assert!(home.index.added("notes").await.unwrap().is_empty());
}

#[tokio::test]
async fn an_apps_items_go_when_its_turned_off_updated_or_uninstalled() {
    let home = Home::new(&[]).await;
    let index = &home.index;
    let add = async |app: &str| index.add(app, vec![note("1", "Milk", "", 1)]).await;
    add("notes").await.unwrap();
    add("other").await.unwrap();
    index.set_app("notes", false).await.unwrap();
    assert!(index.added("notes").await.unwrap().is_empty());
    assert!(add("notes").await.is_err());
    index.set_app("notes", true).await.unwrap();

    index.app_version("notes", "1").await.unwrap();
    add("notes").await.unwrap();
    index.app_version("notes", "1").await.unwrap();
    assert_eq!(items(index, "notes", "milk").await.len(), 1);
    index.app_version("notes", "2").await.unwrap();
    assert!(items(index, "notes", "milk").await.is_empty());

    add("notes").await.unwrap();
    index.pick(Pick { query: "milk".into(), key: "app/notes#/note/1".into() }).await.unwrap();
    Search::new(&home.dir).forget_app("notes").await.unwrap();
    assert!(items(index, "notes", "milk").await.is_empty());
    assert!(index.picks().await.unwrap().is_empty());
    assert_eq!(items(index, "other", "milk").await.len(), 1);
}

#[tokio::test]
async fn remembers_picks_for_each_person() {
    let home = Home::new(&[]).await;
    let pick = |query: &str, key: &str| Pick { query: query.into(), key: key.into() };
    home.index.pick(pick("te", "settings")).await.unwrap();
    home.index.pick(pick(" Te ", "terminal")).await.unwrap();
    home.index.pick(pick("te", "terminal")).await.unwrap();
    assert_eq!(home.index.picks().await.unwrap(), [pick("te", "terminal"), pick("te", "settings")]);
    let search = Search::new(&home.dir);
    assert!(search.of("sam").await.unwrap().picks().await.unwrap().is_empty());
    search.forget("ada").await.unwrap();
    assert!(search.of("ada").await.unwrap().picks().await.unwrap().is_empty());
}

#[tokio::test]
#[ignore = "a measurement, for --release"]
async fn how_fast_it_is() {
    let home = Home::new(&[]).await;
    for folder in 0..12_500 {
        let at = home.at(&format!("area {}/project {folder}", folder % 50));
        fs::create_dir_all(&at).unwrap();
        for file in 0..40 {
            fs::write(at.join(format!("IMG_{folder}_{file} holiday report.jpg")), "").unwrap();
        }
    }
    let time = Instant::now();
    home.check().await;
    println!("first look: {:?}", time.elapsed());
    tokio::time::sleep(Duration::from_secs(3)).await;
    home.check().await;
    let time = Instant::now();
    home.check().await;
    println!("nothing changed: {:?}", time.elapsed());
    for query in ["ho", "holiday", "report 4999", "project 77", "img_12"] {
        let time = Instant::now();
        let found = home.find(query).await.len();
        println!("{query:?}: {found} in {:?}", time.elapsed());
    }
    let index = fs::metadata(home.dir.join("search").join(file_of("ada"))).unwrap();
    println!("index: {} MB", index.len() / 1_000_000);
}

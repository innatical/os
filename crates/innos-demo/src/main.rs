mod catalog;
mod compose;
mod fake;
mod icons;
mod installer;
mod live;
mod machine;
mod panel;
mod passwords;
mod scene;
mod shot;
mod stage;
mod surface;
mod unlock;
mod web;

use scene::Scene;

const HELP: &str = "\
The whole desktop on made-up data, with no server.

  just desktop demo [options] [apps]          open it in an app, with controls beside it
  just desktop shot [options] [apps] out.png  save a picture without opening a window
  just desktop web [options]                  serve the built web interface, for browsers and phones

Apps are files, store, system, deploy, secrets, terminal, settings and manual. Add a place or a
size after @, like files@left, secrets@right or files@560x700. The last one is in front. An app
can start somewhere: 'files#folder:~/Documents' or manual#backups.

  --size 1280x800    the screen's size; several with commas save a picture each
  --scale 2          pixels per point in pictures
  --light            the light theme
  --accent NAME      inndigo, ember, moss, plum or graphite
  --vivid            the vivid app icons
  --icon-pack FILE   an icon pack to use
  --server           a server's interface instead of a desktop's
  --screen NAME      home, sign-in, setup, lock, recovery-key or installer, or unlock or
                     unlock-key for the screen that asks for the disk's password or recovery key
  --ask              an app asking to use a folder
  --confirm          an app asking for the person's password
  --new-phone        a phone that the person's innaticalID just added
  --phone-asks       a phone that wants to read what's copied
  --data FILE        answers to use instead of the usual ones, as JSON like the files in
                     crates/innos-demo/data. A later file goes over an earlier one
  --installed APPS   the store's apps that are installed, by name or ID, like 'firefox,obs studio',
                     or none
  --offline          a few made-up store apps without icons, instead of the real store

Pictures can also do things first, in the order given:

  --click X,Y        click a point
  --right-click X,Y  open the menu there
  --drag X,Y:X,Y     drag from one point to another
  --scroll X,Y:DOWN  scroll down at a point, or up if it's negative
  --press KEYS       press keys, like super-space or escape
  --type TEXT        type text
  --wait SECONDS     let time pass, for numbers that are measured over a while
";

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let (mode, rest) = args.split_first().map_or(("", &[][..]), |(mode, rest)| (mode.as_str(), rest));
    let done = match mode {        "live" => Scene::parse(rest).and_then(|(scene, _)| live::run(scene)),
        "shot" => Scene::parse(rest).and_then(|(scene, out)| shot::run(&scene, &out.unwrap_or_else(|| "desktop.png".into()))),
        "web" => Scene::parse(rest).and_then(|(scene, _)| web::run(Scene { server: true, ..scene })),
        _ => {
            print!("{HELP}");
            return;
        }
    };
    if let Err(error) = done {
        eprintln!("{error:#}\n\n{HELP}");
        std::process::exit(1);
    }
}

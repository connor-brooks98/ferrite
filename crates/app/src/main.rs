#[global_allocator]
static ALLOC: app::big_alloc::BigAlloc = app::big_alloc::BigAlloc;

fn main() {
    if std::env::args_os().nth(1).is_some_and(|a| a == "--viewer") {
        // Before anything big is allocated (see big_alloc::enable).
        app::big_alloc::enable();
        app::ui::viewer::run()
    } else {
        app::ui::run()
    }
}

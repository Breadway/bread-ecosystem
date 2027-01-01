slint::include_modules!();

mod look;

fn main() {
    slint::ComponentHandle::run(&AppWindow::new().expect("window")).expect("ui");
}

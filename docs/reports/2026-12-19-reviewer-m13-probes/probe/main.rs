use std::sync::Arc;
use gorca_speech::{
    DictScope, How, LangPlan, Punct, SymbolLayer, SymbolLayers, SymbolTables, TextRuntime,
    TextSnapshot, apply_to_text,
};
use gorca_speech::dict::DictSet;

fn rt(symbols: SymbolTables, scope: DictScope) -> TextRuntime {
    let snap = Arc::new(TextSnapshot::new(Arc::new(symbols), Arc::new(DictSet::empty())));
    TextRuntime::new(snap, Arc::new(scope), LangPlan::default())
}

fn main() {
    let shipped = SymbolTables::build(&SymbolLayers::shipped_only());
    let user_layers = SymbolLayers::shipped_only()
        .with_user(SymbolLayer::new("en", "a\t\tall\tnever\n", "user-symbols-en.dic"));
    let user = SymbolTables::build(&user_layers);
    let ext_layers = SymbolLayers::shipped_only()
        .with_extension(SymbolLayer::new("en", "a\t\tall\tnever\n", "ext-symbols-en.dic"));
    let ext = SymbolTables::build(&ext_layers);

    let off = DictScope::off();
    println!("shipped normal: {:?}", apply_to_text(&rt(shipped, DictScope::new()), "a b", "en", How::Text, Punct::Some));
    println!("user + scope.off(): {:?}", apply_to_text(&rt(user, off.clone()), "a b", "en", How::Text, Punct::Some));
    println!("ext + scope.off(): {:?}", apply_to_text(&rt(ext, off), "a b", "en", How::Text, Punct::Some));
    println!("object-only How::Text: {:?}", apply_to_text(&rt(SymbolTables::build(&SymbolLayers::shipped_only()), DictScope::new()), "\u{FFFC}", "en", How::Text, Punct::Some));
    println!("object-only How::Char: {:?}", apply_to_text(&rt(SymbolTables::build(&SymbolLayers::shipped_only()), DictScope::new()), "\u{FFFC}", "en", How::Char, Punct::Some));
}

use std::sync::Arc;
use gorca_config::profiles::{
    AppFacts, FocusFacts, ProfileLoader, ProfileSnapshot, build_layers_with,
    build::ExtLayers,
};
use gorca_config::load;
use gorca_config::Presets;
use gorca_speech::{
    DictScope, How, LangPlan, Punct, TextRuntime, TextSnapshot, apply_to_text,
    dict::{DictSet, compile_rules, parse_profile_dictionary},
};

fn main() {
    let generic = "[profile]\nname = \"Generic\"\ntrigger = [{ app = { name = [\"firefox\"] } }]\n[[dictionary]]\nmatch = \"word\"\npattern = \"zorba\"\nreplace = \"generic-rule\"\n";
    let specific = "[profile]\nname = \"Specific\"\ntrigger = [{ app = { name = [\"firefox\"], desktop_id = [\"firefox.desktop\"] } }]\n[[dictionary]]\nmatch = \"word\"\npattern = \"zorba\"\nreplace = \"specific-rule\"\n";
    let files = vec![("generic".to_owned(), generic.to_owned()), ("specific".to_owned(), specific.to_owned())];
    let g = load(None, &Presets::builtin());
    let mut loader = ProfileLoader::new();
    let built = build_layers_with(&g.patch, g.hash, &files, &ExtLayers::default(), &mut loader);
    println!("diags: {:?}", built.diags.iter().map(|(_, d)| d.to_string()).collect::<Vec<_>>());
    let facts = FocusFacts {
        app: Some(AppFacts { name: "firefox", exe: None, desktop_id: Some("firefox.desktop") }),
        ..FocusFacts::default()
    };
    let matching = built.set.matching(&facts);
    println!("matching order: {:?}", matching.iter().map(|m| (built.set.get(m.id).map(|p| p.id.clone()), m.spec)).collect::<Vec<_>>());
    let snap = ProfileSnapshot::new(built.set.clone(), built.base.clone());
    let key = snap.focus_key_for(&facts);
    let user: Vec<String> = snap.interner().set(key.user).iter().map(|id| built.set.get(*id).map(|p| p.id.clone()).unwrap_or_default()).collect();
    println!("key.user (scope order): {:?}", user);
    // Build a DictSet with both profiles and apply them in this order.
    let mut dicts = DictSet::default();
    for (name, text) in &files {
        let parsed = parse_profile_dictionary(text, gorca_speech::dict::Source::profile(name));
        let layer = compile_rules(&parsed.rules, gorca_speech::dict::Limits::default()).expect("compile");
        dicts.set_profile(name, Arc::new(layer));
    }
    let snap_text = Arc::new(TextSnapshot::new(Arc::new(gorca_speech::SymbolTables::build(&Default::default())), Arc::new(dicts)));
    let mut scope = DictScope::new();
    scope.profiles = user.into_iter().map(Into::into).collect();
    let rt = TextRuntime::new(snap_text, Arc::new(scope), LangPlan::default());
    println!("applied to zorba: {:?}", apply_to_text(&rt, "zorba", "en", How::Text, Punct::Some));
}

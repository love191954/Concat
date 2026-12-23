// SPDX-License-Identifier: AGPL-3.0-or-later
use crate::{
    child, doc_view, host,
    panes::{Msg, captions::caption_base, speech::SpeechMsg},
    ui::{App, Director},
};
use concat_doc::commands::Cue;
use concat_host::captions::{CAPTION_OFFSETS, CAPTION_SIZES, place_captions};
use slint::ComponentHandle;
use std::{
    path::{Path, PathBuf},
    process::Command,
};

#[derive(serde::Deserialize)]
struct Caption {
    start: f64,
    len: f64,
    words: String,
}
#[derive(serde::Deserialize)]
struct ResultBoard {
    source: String,
    board: String,
    summary: String,
    speech: String,
    style: i32,
    pace: i32,
    captions: Vec<Caption>,
}

fn invoke(root: &Path, input: serde_json::Value) -> Result<ResultBoard, String> {
    let io = |e: std::io::Error| format!("编导组件无法运行，请检查安装目录或重新安装。{e}");
    let exe = std::env::current_exe().map_err(io)?;
    let dir = exe.parent().ok_or("找不到安装目录")?.join("motion");
    let mut cmd = Command::new(dir.join(child::exe("node")));
    cmd.arg(dir.join("director.mjs"))
        .arg(root)
        .env_remove("NODE_OPTIONS")
        .env_remove("NODE_PATH");
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x08000000);
    }
    // The payload goes down while the answer is read: writing all of it
    // first and waiting afterwards deadlocks once it is larger than a pipe
    // and the script answers before it has read everything.
    let (out, sent) = child::run_with_input(&mut cmd, input.to_string().as_bytes()).map_err(io)?;
    if !out.status.success() {
        return Err(String::from_utf8_lossy(&out.stderr)
            .chars()
            .take(220)
            .collect());
    }
    sent.map_err(io)?;
    serde_json::from_slice(&out.stdout).map_err(|_| "无法读取分镜结果".to_owned())
}

pub(super) fn reset(app: &App) {
    let ui = app.global::<Director>();
    let key = host::project_epoch().to_string();
    if ui.get_project_key().as_str() != key.as_str() {
        ui.set_project_key(key.into());
        ui.set_busy(false);
        ui.set_script("".into());
        ui.set_board("".into());
        ui.set_summary("".into());
    }
}

pub(super) fn bind(app: &App) {
    app.global::<Director>().on_run(|action|host::Shell::with(|shell,app|{
 let ui=app.global::<Director>();
 if ui.get_busy(){return;}
 let studio=shell.studio.borrow();
 let Some(root)=studio.session.as_ref().map(|s|PathBuf::from(s.path())) else{
 ui.set_summary("请先打开工程".into());return;
 };
 let at=f64::from(studio.playhead.max(0.0));
 let action=action.to_string();
 let input=serde_json::json!({"action":action,"source":ui.get_script().to_string(),"board":ui.get_board().to_string(),
 "model":ui.get_model_name().to_string(),"ai":ui.get_engine()==1,"style":ui.get_style_index(),"pace":ui.get_pace()});
 ui.set_busy(true);
 host::spawn_long_in_project(move||invoke(&root,input),move|studio,app,_,result|{
 let ui=app.global::<Director>();
 ui.set_busy(false);
 let out=match result {Ok(out)=>out,Err(msg)=>{ui.set_summary(msg.into());return;}};
 let msg=match action.as_str(){
 "draft"|"load"=>{
 ui.set_script(out.source.into());ui.set_board(out.board.into());
 ui.set_style_index(out.style);ui.set_pace(out.pace);
 if action=="load"{"已读取"}else{"请校对并保存"}
 }
 "speech" if studio.speech.running=>"请等待当前配音完成",
 "speech"=>{
 studio.handle(Msg::Speech(SpeechMsg::Open));
 studio.speech.clip=None;
 studio.speech.text=out.speech;
 "旁白已送到文字转语音"
 }
 "place"=>{
 let (base,scale)=caption_base(studio);
 let cues=out.captions.into_iter().map(|c|Cue{start:doc_view::tick(at+c.start),len:doc_view::len(c.len),words:c.words,times:Vec::new(),heard:None}).collect();
 if place_captions(cues,(CAPTION_OFFSETS[0],CAPTION_SIZES[1]*scale),base.as_ref()).and_then(|cmd|studio.apply(cmd)).is_some(){
 "已保存并添加字幕轨"
 }else{"已保存，字幕未能添加"}
 }
 _=>"已保存分镜"
 };
 ui.set_summary(format!("{} · {msg}",out.summary).into());
 });
 }));
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The shape `motion/director.mjs` answers with. Renaming a field here
    /// without renaming it there makes every run end in 「无法读取分镜结果」,
    /// so the contract is pinned on this side.
    #[test]
    fn the_board_the_director_answers_with_is_read() {
        let board: ResultBoard = serde_json::from_str(
            r#"{
                "source": "口播稿",
                "board": "1. 开场",
                "summary": "已生成",
                "speech": "旁白文本",
                "style": 2,
                "pace": 3,
                "captions": [
                    {"start": 0.0, "len": 1.5, "words": "第一句"},
                    {"start": 1.5, "len": 2.0, "words": "第二句"}
                ]
            }"#,
        )
        .expect("a board");
        assert_eq!(board.source, "口播稿");
        assert_eq!(board.board, "1. 开场");
        assert_eq!(board.summary, "已生成");
        assert_eq!(board.speech, "旁白文本");
        assert_eq!((board.style, board.pace), (2, 3));
        assert_eq!(board.captions.len(), 2);
        assert_eq!(board.captions[1].start, 1.5);
        assert_eq!(board.captions[1].len, 2.0);
        assert_eq!(board.captions[1].words, "第二句");
    }

    /// Nothing is defaulted: a board with a field missing is refused whole,
    /// because a caption placed at a guessed time is worse than none.
    #[test]
    fn a_board_missing_a_field_is_refused() {
        let without_captions =
            r#"{"source":"","board":"","summary":"","speech":"","style":0,"pace":0}"#;
        assert!(serde_json::from_str::<ResultBoard>(without_captions).is_err());
        assert!(serde_json::from_str::<Caption>(r#"{"start":0.0,"len":1.0,"words":"x"}"#).is_ok());
        assert!(serde_json::from_str::<Caption>(r#"{"start":0.0,"words":"x"}"#).is_err());
        // What the script adds on top is ignored, not an error.
        let extra = r#"{"source":"","board":"","summary":"","speech":"","style":0,"pace":0,
            "captions":[],"took":1.5}"#;
        assert!(serde_json::from_str::<ResultBoard>(extra).is_ok());
    }
}

//! 起動して読み込んだデータを、使い始める前に整える処理。

use super::{Core, settings_workspace};
use crate::scheduled::OriginOf;
use std::collections::HashSet;

impl Core {
    /// 読み込んだエージェントとチャンネルの、欠けている所と食い違う所を直します（起動時に 1 度）。
    pub(crate) fn tidy_loaded(&mut self) {
        self.name_agents();
        for index in 0..self.channels.len() {
            self.check_members(index);
            self.close_past_plans(index);
        }
        self.pin_channel_folders();
        self.read_stopped_works();
    }

    /// 前回止まった作業の、元の依頼を読みます。まだ何も始めていないので、予約の元はすべて前回の物です。
    fn read_stopped_works(&mut self) {
        for index in 0..self.agents.len() {
            let agent = &self.agents[index];
            if agent.resume_offer {
                let origin = self.scheduled.origin(OriginOf::Agent, &agent.key);
                self.agents[index].stopped = origin;
            }
        }
        self.note_wakeup_origins();
    }

    /// 名前の無いエージェントと、同じチャンネルの中で名前が重なるエージェントに名前を付けます。
    fn name_agents(&mut self) {
        let mut names = HashSet::new();
        for index in 0..self.agents.len() {
            let agent = &self.agents[index];
            let channel = agent.channel.clone();
            if agent.name.is_empty() || !names.insert((channel.clone(), agent.name.clone())) {
                let name = self.next_agent_name(&channel);
                names.insert((channel, name.clone()));
                self.agents[index].name = name;
            }
        }
    }

    /// 読み込めなかったエージェントとほかのチャンネルのエージェントを、メンバーから外します。マスターがいなければ作ります。
    fn check_members(&mut self, index: usize) {
        let id = self.channels[index].id.clone();
        let home = self.agents.iter().filter(|agent| agent.channel == id);
        let keys: HashSet<String> = home.map(|agent| agent.key.clone()).collect();
        let channel = &mut self.channels[index];
        channel.members.retain(|member| keys.contains(member));
        if keys.contains(&channel.master) {
            return;
        }
        let folder = channel.workspace.clone();
        let folder = folder.or_else(|| settings_workspace(&self.settings));
        let master = self.add_agent(folder, &id);
        let key = self.agents[master].key.clone();
        let channel = &mut self.channels[index];
        channel.master = key.clone();
        channel.members.insert(0, key);
        self.save_agent(master);
        self.save_channel(index);
    }

    /// 作業フォルダの無いチャンネルに、マスターのフォルダを決めておきます（以前のバージョンのデータ）。
    fn pin_channel_folders(&mut self) {
        for index in 0..self.channels.len() {
            if self.channels[index].workspace.is_some() {
                continue;
            }
            let master = self.agent_index(&self.channels[index].master);
            let folder = master.and_then(|master| self.agents[master].workspace.clone());
            if folder.is_some() {
                self.channels[index].workspace = folder;
                self.save_channel(index);
            }
        }
    }
}

# Changelog

## [0.5.1](https://github.com/contest-keeper/ck-hub/compare/v0.5.0...v0.5.1) (2026-12-06)


### Bug Fixes

* harden submission matching, history depth, and timestamp validation ([#260](https://github.com/contest-keeper/ck-hub/issues/260)) ([fbe5c20](https://github.com/contest-keeper/ck-hub/commit/fbe5c204ccc361e3c2028fe8d68aedf953babaa3))
* remove plaintext wifi leak on legacy profile routes and check registry org ([#262](https://github.com/contest-keeper/ck-hub/issues/262)) ([edf377f](https://github.com/contest-keeper/ck-hub/commit/edf377feae5578c4986d65cd179004d767b1e10f))
* show a submission as a card in the stick details instead of a squeezed table row ([#264](https://github.com/contest-keeper/ck-hub/issues/264)) ([3359be7](https://github.com/contest-keeper/ck-hub/commit/3359be71f5a7b26be2824b0443b4782d4c334d7a))


### Performance Improvements

* memoize per-stick event summaries between new events ([#263](https://github.com/contest-keeper/ck-hub/issues/263)) ([9544ec4](https://github.com/contest-keeper/ck-hub/commit/9544ec4de7488aaecf2bed08d31914ad49e0e6bb))

## [0.5.0](https://github.com/contest-keeper/ck-hub/compare/v0.4.3...v0.5.0) (2026-12-06)


### Features

* check the last 10 submissions of every account and show when history cannot be read ([#234](https://github.com/contest-keeper/ck-hub/issues/234)) ([aabca31](https://github.com/contest-keeper/ck-hub/commit/aabca31636d353e421b61c74d78c00f0b3cf58b3))
* edit the whole firewall list of a contest or stick as text ([#237](https://github.com/contest-keeper/ck-hub/issues/237)) ([d92f4cc](https://github.com/contest-keeper/ck-hub/commit/d92f4cc99f26556444794527a86c825287d985d4))
* list a stick's network alerts and show the name it reported ([#232](https://github.com/contest-keeper/ck-hub/issues/232)) ([2255d42](https://github.com/contest-keeper/ck-hub/commit/2255d421237974f299e87e7f9508fc3724362eaa))
* name the experimental light image on the downloads page ([#241](https://github.com/contest-keeper/ck-hub/issues/241)) ([6d34528](https://github.com/contest-keeper/ck-hub/commit/6d34528b3b52939dc1c5ce48e39f0d5e404fcf98))
* read the account event and show identity required per stick ([#231](https://github.com/contest-keeper/ck-hub/issues/231)) ([d0c8274](https://github.com/contest-keeper/ck-hub/commit/d0c8274386046a9915fa2ece2f88872e0a552d81))
* record profile, submissions, standings and contest pages as account activity ([#238](https://github.com/contest-keeper/ck-hub/issues/238)) ([829cd27](https://github.com/contest-keeper/ck-hub/commit/829cd271f338c4e2a1ca4d614310fa033d10b7d5))
* say why a submission is a suspect and show accounts and activity per stick ([#230](https://github.com/contest-keeper/ck-hub/issues/230)) ([d80e2a6](https://github.com/contest-keeper/ck-hub/commit/d80e2a6946604cf9da89e65aa158c6b1f4d1bafd))
* show a stick's recordings as a grid with filters ([#243](https://github.com/contest-keeper/ck-hub/issues/243)) ([237f2a8](https://github.com/contest-keeper/ck-hub/commit/237f2a82ed1e8a55680daac98afdc4a1e1929dbe))
* show the state of every stick on the actions page and give each action its own button ([#240](https://github.com/contest-keeper/ck-hub/issues/240)) ([a80f9a4](https://github.com/contest-keeper/ck-hub/commit/a80f9a447a6e6b57502ca849e868091f0ce3d798))
* show what needs attention in colour on the bell and the overview ([#242](https://github.com/contest-keeper/ck-hub/issues/242)) ([9da5b9d](https://github.com/contest-keeper/ck-hub/commit/9da5b9d405c9c1546dd473af7f7161626242da37))
* tidy dashboard tables, recording toggle and firewall tab ([#229](https://github.com/contest-keeper/ck-hub/issues/229)) ([4fa9be3](https://github.com/contest-keeper/ck-hub/commit/4fa9be3437ebddbc1c06e5a2126293d2c06f64a9))


### Bug Fixes

* check the history of vjudge accounts that only an account event names ([#259](https://github.com/contest-keeper/ck-hub/issues/259)) ([48f5cc9](https://github.com/contest-keeper/ck-hub/commit/48f5cc96c2744861bf61ef824fbdd66c7ff7906b))
* count refused pairing codes that do not exist ([#251](https://github.com/contest-keeper/ck-hub/issues/251)) ([4972b6d](https://github.com/contest-keeper/ck-hub/commit/4972b6d859dfb9c0172ffa612b468725fa2ed45f))
* enforce per-stick upload checks before chunk slots and bound rate limiters ([#257](https://github.com/contest-keeper/ck-hub/issues/257)) ([74763ee](https://github.com/contest-keeper/ck-hub/commit/74763ee32f71e218bf3936e279463ef88dc1ce59))
* give actions its own icon and keep profile edits out of recent activity ([#235](https://github.com/contest-keeper/ck-hub/issues/235)) ([6131011](https://github.com/contest-keeper/ck-hub/commit/6131011cc7dc5df947d252b1d775d9c267c5aaec))
* keep an enrolment that worked when the disk-write counter fails ([#254](https://github.com/contest-keeper/ck-hub/issues/254)) ([5123d22](https://github.com/contest-keeper/ck-hub/commit/5123d22fc0165f469bc59cc16ceb07c5601dd6e1))
* keep part of the daily mail for resets and invitations ([#250](https://github.com/contest-keeper/ck-hub/issues/250)) ([18e7022](https://github.com/contest-keeper/ck-hub/commit/18e7022458cd2bcd35d65553dce5e94a06125171))
* send an announcement to the ticked sticks and make conversations easy to read ([#236](https://github.com/contest-keeper/ck-hub/issues/236)) ([acb3f95](https://github.com/contest-keeper/ck-hub/commit/acb3f9534741d5ea33f4f4a41d32efd66097f78e))
* stop spreadsheet formulas in the stick export ([#253](https://github.com/contest-keeper/ck-hub/issues/253)) ([d1c697a](https://github.com/contest-keeper/ck-hub/commit/d1c697a2bbc2fba934a0a2febf72d45816b4f594))

## [0.4.3](https://github.com/contest-keeper/ck-hub/compare/v0.4.2...v0.4.3) (2026-12-04)


### Bug Fixes

* keep an older request from moving the sweep marker back ([#226](https://github.com/contest-keeper/ck-hub/issues/226)) ([c200ef8](https://github.com/contest-keeper/ck-hub/commit/c200ef81cd4dbbd5915c5e525cc4bae082f45f3d))

## [0.4.2](https://github.com/contest-keeper/ck-hub/compare/v0.4.1...v0.4.2) (2026-12-04)


### Bug Fixes

* look for old counts at most once a second ([#224](https://github.com/contest-keeper/ck-hub/issues/224)) ([e647639](https://github.com/contest-keeper/ck-hub/commit/e6476391cdb837593f4cdf9b2dcb9f6e43ea4ea9))

## [0.4.1](https://github.com/contest-keeper/ck-hub/compare/v0.4.0...v0.4.1) (2026-12-04)


### Bug Fixes

* forget a batch on logout and organization change ([#220](https://github.com/contest-keeper/ck-hub/issues/220)) ([7945663](https://github.com/contest-keeper/ck-hub/commit/79456630d365a6a3aea3895ed5508f2e4f547940))
* keep login counters apart and bound the source counters ([#218](https://github.com/contest-keeper/ck-hub/issues/218)) ([7525ca5](https://github.com/contest-keeper/ck-hub/commit/7525ca565065425a8f77d904abc0ca2a8355f578))
* keep new sources limited when the counters are full ([#222](https://github.com/contest-keeper/ck-hub/issues/222)) ([785ce99](https://github.com/contest-keeper/ck-hub/commit/785ce9919559384d3bfcf2f5df67af10c2556a6d))
* keep the progress of a partly failed send and every message of a thread ([#219](https://github.com/contest-keeper/ck-hub/issues/219)) ([ada6724](https://github.com/contest-keeper/ck-hub/commit/ada67240ef37c4fc01aef1b6839f8e409c94580c))

## [0.4.0](https://github.com/contest-keeper/ck-hub/compare/v0.3.3...v0.4.0) (2026-12-04)


### Features

* accept webp wallpapers in contest profiles ([#189](https://github.com/contest-keeper/ck-hub/issues/189)) ([0093964](https://github.com/contest-keeper/ck-hub/commit/0093964f480678bea6494acecbce855c77666d16))
* add a messages tab to the stick popup and show stick names ([#200](https://github.com/contest-keeper/ck-hub/issues/200)) ([eacaf6f](https://github.com/contest-keeper/ck-hub/commit/eacaf6f464fca2e8ed6af96213763df4d62d35df))
* add messages view with a thread per stick ([#199](https://github.com/contest-keeper/ck-hub/issues/199)) ([b5e038c](https://github.com/contest-keeper/ck-hub/commit/b5e038ce19e9b71d6e85d75589e7a7b08daf0664))
* add screenshot command and team name from the stick ([#196](https://github.com/contest-keeper/ck-hub/issues/196)) ([d7c541d](https://github.com/contest-keeper/ck-hub/commit/d7c541d2e35752dc01efb2a75b1c69d0031cf0ad))
* close hub dialogs with one x and drop page descriptions ([#195](https://github.com/contest-keeper/ck-hub/issues/195)) ([a4d52c1](https://github.com/contest-keeper/ck-hub/commit/a4d52c16736a5f5278e13adcecb08587b84dd8ce))
* give each contest a stick admin password ([#194](https://github.com/contest-keeper/ck-hub/issues/194)) ([e615564](https://github.com/contest-keeper/ck-hub/commit/e61556414a2f1ebda02630ce46dd83aa0bb4734f))
* let owners change a member's role ([#184](https://github.com/contest-keeper/ck-hub/issues/184)) ([22a5b6f](https://github.com/contest-keeper/ck-hub/commit/22a5b6f1b2771b19c26a383c45ef3b75e1461e90))
* link the privacy notice and the terms from the hub page ([#214](https://github.com/contest-keeper/ck-hub/issues/214)) ([982c3ba](https://github.com/contest-keeper/ck-hub/commit/982c3ba3ae7e9c8b9acb59fa1dfbc05479f68252))
* list contests and recent activity on the overview ([#198](https://github.com/contest-keeper/ck-hub/issues/198)) ([5460f35](https://github.com/contest-keeper/ck-hub/commit/5460f35d36776b07b3ba952cce8846c3ce72a956))
* manage allowed sites from the hub and flag lost reports ([#203](https://github.com/contest-keeper/ck-hub/issues/203)) ([13fbd75](https://github.com/contest-keeper/ck-hub/commit/13fbd751c4944bc67b8384a16319e13def58aea8))
* polish hub design tokens, shell and pages ([31a55de](https://github.com/contest-keeper/ck-hub/commit/31a55de02b2efada2951732bb83368c1a7d89d82))
* run batches of actions on sticks and control recording ([#202](https://github.com/contest-keeper/ck-hub/issues/202)) ([85aa383](https://github.com/contest-keeper/ck-hub/commit/85aa3831df4744a67cb8c68ef89aeca5f856f5ac))
* send bilingual text and html mail and tell of a changed password ([#206](https://github.com/contest-keeper/ck-hub/issues/206)) ([26ecede](https://github.com/contest-keeper/ck-hub/commit/26ecede33941f539040b5875a6d56ac72c14afb7))
* show captured submission ids and only signed-in people ([#192](https://github.com/contest-keeper/ck-hub/issues/192)) ([2ef4aa1](https://github.com/contest-keeper/ck-hub/commit/2ef4aa1bb851ac2eb9dd53ae77afa5250d118f28))
* show round start and end and redesign contests and profiles ([#197](https://github.com/contest-keeper/ck-hub/issues/197)) ([26c57ca](https://github.com/contest-keeper/ck-hub/commit/26c57cafaa0575aaa81e175c71789c24d8b2fa75))
* tell organizers when a stick's reports arrived late ([#188](https://github.com/contest-keeper/ck-hub/issues/188)) ([ce0bf18](https://github.com/contest-keeper/ck-hub/commit/ce0bf18f84b7ea5b0479fd835334e27ddb40c2fd))


### Bug Fixes

* bump ck-protocol to 0.8.0 ([#216](https://github.com/contest-keeper/ck-hub/issues/216)) ([98ece52](https://github.com/contest-keeper/ck-hub/commit/98ece5290eaa987ce71fb61d259b7c1a4afb4292))
* count a late login from when it happened, not when it arrived ([#185](https://github.com/contest-keeper/ck-hub/issues/185)) ([3124e05](https://github.com/contest-keeper/ck-hub/commit/3124e05d60fa39b6588eca68de77b3b49bf12d55))
* let a contest have at most one round ([#193](https://github.com/contest-keeper/ck-hub/issues/193)) ([f7aa934](https://github.com/contest-keeper/ck-hub/commit/f7aa934e8a716078c469f8b0579263754ebe0c60))
* let nobody change their own role ([#191](https://github.com/contest-keeper/ck-hub/issues/191)) ([751a494](https://github.com/contest-keeper/ck-hub/commit/751a49488d7e38cfcf145346abd451c08059e931))
* limit how much mail strangers can ask for ([#210](https://github.com/contest-keeper/ck-hub/issues/210)) ([d1303f6](https://github.com/contest-keeper/ck-hub/commit/d1303f638bd6c2cfa8235eaecb9507cfc12d50dd))
* read a hidden vjudge contest from its public ranking ([#190](https://github.com/contest-keeper/ck-hub/issues/190)) ([f7c95f3](https://github.com/contest-keeper/ck-hub/commit/f7c95f3e22fb11480380fe835973b598161d83cb))
* remove expired data every hour, not only when new data arrives ([#207](https://github.com/contest-keeper/ck-hub/issues/207)) ([3916aec](https://github.com/contest-keeper/ck-hub/commit/3916aec313e8497e2d3913ee0557a8313b629a7f))
* report the released version ([#209](https://github.com/contest-keeper/ck-hub/issues/209)) ([8e87d7d](https://github.com/contest-keeper/ck-hub/commit/8e87d7d7f0e9a9cb384490cad699640a3b37ea72))
* take events held through an outage for a day after the contest window ([#186](https://github.com/contest-keeper/ck-hub/issues/186)) ([0911d6e](https://github.com/contest-keeper/ck-hub/commit/0911d6e272ddd487da939288af5a2363eda48fbf))
* tell browsers to use https only ([#211](https://github.com/contest-keeper/ck-hub/issues/211)) ([d277739](https://github.com/contest-keeper/ck-hub/commit/d277739efe1d427f60832dce58652333848fb6a9))

## [0.3.3](https://github.com/contest-keeper/ck-hub/compare/v0.3.2...v0.3.3) (2026-12-02)


### Bug Fixes

* give the help dialog heading default text ([#181](https://github.com/contest-keeper/ck-hub/issues/181)) ([33d150e](https://github.com/contest-keeper/ck-hub/commit/33d150ee36cd1319e6ebc3c1e98f026160d0258f))

## [0.3.2](https://github.com/contest-keeper/ck-hub/compare/v0.3.1...v0.3.2) (2026-12-02)


### Bug Fixes

* do not retry a failed automatic invitation for the same organization ([#176](https://github.com/contest-keeper/ck-hub/issues/176)) ([19f18c6](https://github.com/contest-keeper/ck-hub/commit/19f18c68751de5258d33532517e001d11a4aa38a))
* key automatic invitation attempts by account and keep the navigation guard ([#178](https://github.com/contest-keeper/ck-hub/issues/178)) ([46eb446](https://github.com/contest-keeper/ck-hub/commit/46eb446ab58a573b78bd85ac58316315bff19526))
* update the yanked pin-project-lite ([#179](https://github.com/contest-keeper/ck-hub/issues/179)) ([95ceda6](https://github.com/contest-keeper/ck-hub/commit/95ceda60a3141eea49b8ed002257dc349901b42f))

## [0.3.1](https://github.com/contest-keeper/ck-hub/compare/v0.3.0...v0.3.1) (2026-12-02)


### Bug Fixes

* address review findings on the promotion to main ([370548d](https://github.com/contest-keeper/ck-hub/commit/370548d7c12cc041c0d902a2d800f41169e6bedc))
* stop release-please bumping files that need a lock and licence update ([#175](https://github.com/contest-keeper/ck-hub/issues/175)) ([b74ca5e](https://github.com/contest-keeper/ck-hub/commit/b74ca5e10fc436548daef3311919f61c5523162d))

## [0.3.0](https://github.com/contest-keeper/ck-hub/compare/v0.2.0...v0.3.0) (2026-12-02)


### Features

* hold uninvited sign-ups for approval and show open invitations ([#168](https://github.com/contest-keeper/ck-hub/issues/168)) ([53baaf2](https://github.com/contest-keeper/ck-hub/commit/53baaf271e4ff64bddb7824937fadc0d5f05c25b))
* keep an activity log for each organization ([#169](https://github.com/contest-keeper/ck-hub/issues/169)) ([c7e71b2](https://github.com/contest-keeper/ck-hub/commit/c7e71b2a982c09ef4257ae3275016a407ffe0aa5))


### Bug Fixes

* make user facing messages clearer and more formal ([#171](https://github.com/contest-keeper/ck-hub/issues/171)) ([a705680](https://github.com/contest-keeper/ck-hub/commit/a7056802f39b879be5befab84e5a89706700c434))

## [0.2.0](https://github.com/contest-keeper/ck-hub/compare/v0.1.0...v0.2.0) (2026-12-02)


### Features

* rebuild the hub pages on the design handoff ([#162](https://github.com/contest-keeper/ck-hub/issues/162)) ([0423172](https://github.com/contest-keeper/ck-hub/commit/042317291e380e8dfd9813aa3e9a64abfb964b8e))
* restyle the hub modern look to the design handoff ([#160](https://github.com/contest-keeper/ck-hub/issues/160)) ([8c0f01a](https://github.com/contest-keeper/ck-hub/commit/8c0f01a82ba60f04e909f8085a7be34fba8878a0))
* show stick changes in the hub bell ([#167](https://github.com/contest-keeper/ck-hub/issues/167)) ([5aba06c](https://github.com/contest-keeper/ck-hub/commit/5aba06c4c571701ac4f8a379c65c44683b09e59a))


### Bug Fixes

* open the account menu and keep the people buttons small ([#165](https://github.com/contest-keeper/ck-hub/issues/165)) ([86e691e](https://github.com/contest-keeper/ck-hub/commit/86e691e5ac609b8d8ccecedc1f1949638af7a622))
* resolve SonarCloud findings ([#166](https://github.com/contest-keeper/ck-hub/issues/166)) ([290e54a](https://github.com/contest-keeper/ck-hub/commit/290e54aa1709bf9deecbc70cb49804075aeeeb0a))
* use the real icon, show loading, and repair the Hub pages ([#163](https://github.com/contest-keeper/ck-hub/issues/163)) ([26362e4](https://github.com/contest-keeper/ck-hub/commit/26362e424dc3cb2c993706b26030217ec71ac2df))

## 0.1.0 (2026-12-01)


### Features

* add a hub load simulator and the capacity findings ([#62](https://github.com/contest-keeper/ck-hub/issues/62)) ([6926d7e](https://github.com/contest-keeper/ck-hub/commit/6926d7e8a1084e77bb435c6b11b858b7272fa691))
* add appearance settings with four look and theme combinations ([#104](https://github.com/contest-keeper/ck-hub/issues/104)) ([c9213ed](https://github.com/contest-keeper/ck-hub/commit/c9213ed3d21e9f07dae9d4748e9817d5bebf8df3))
* add classic and modern themes and filters to the dashboard ([#13](https://github.com/contest-keeper/ck-hub/issues/13)) ([a61b121](https://github.com/contest-keeper/ck-hub/commit/a61b1219f9e642521eb177ad4f1b28a99dc83cee))
* add command buttons and history to the hub page ([#55](https://github.com/contest-keeper/ck-hub/issues/55)) ([95a7294](https://github.com/contest-keeper/ck-hub/commit/95a7294dda8c875a0ae7e93c533bc45f3504a07b))
* add one-time enrolment codes for new sticks ([#56](https://github.com/contest-keeper/ck-hub/issues/56)) ([4f00c13](https://github.com/contest-keeper/ck-hub/commit/4f00c13f9f27b3516e85ac2a3318c4c7ecfd762b))
* add organizations with memberships and per-organization data ([#23](https://github.com/contest-keeper/ck-hub/issues/23)) ([7392739](https://github.com/contest-keeper/ck-hub/commit/7392739498bcf6e0d1d198a583f6692e971d9c42))
* add organizer accounts and keep the stick list behind a login ([#9](https://github.com/contest-keeper/ck-hub/issues/9)) ([2a51c75](https://github.com/contest-keeper/ck-hub/commit/2a51c75b354e5e448591ec2c914e2b806f3e2a4b))
* add organizer screen unlock ([ee2f181](https://github.com/contest-keeper/ck-hub/commit/ee2f1814e86b08b147d75f04c6409e74ea96a25c))
* add PostgreSQL TLS, a container image and develop and production deploys ([#16](https://github.com/contest-keeper/ck-hub/issues/16)) ([554a0c7](https://github.com/contest-keeper/ck-hub/commit/554a0c7c28b9ea54e7bd5a7f976c08d8c05c3b1d))
* add recordings upload with chunked resumable storage and retention ([#58](https://github.com/contest-keeper/ck-hub/issues/58)) ([cf2dd1c](https://github.com/contest-keeper/ck-hub/commit/cf2dd1c390389a7889aa220807e38482eb9191c8))
* add the image list and signed image download for organizers ([#51](https://github.com/contest-keeper/ck-hub/issues/51)) ([3a7c21e](https://github.com/contest-keeper/ck-hub/commit/3a7c21edc7874880a8f3e0eef4c8d0e243d98a6d))
* add the live page that lists the sticks ([#5](https://github.com/contest-keeper/ck-hub/issues/5)) ([beba465](https://github.com/contest-keeper/ck-hub/commit/beba4657dacdeb5ae78d78f665b67152b579493d))
* add the macOS download link ([#119](https://github.com/contest-keeper/ck-hub/issues/119)) ([42cfa6c](https://github.com/contest-keeper/ck-hub/commit/42cfa6c3e7a88528209f655909fc9e02fa11fd9c))
* add the minimal hub API for signed heartbeats ([#4](https://github.com/contest-keeper/ck-hub/issues/4)) ([c293be6](https://github.com/contest-keeper/ck-hub/commit/c293be6ad058000b703163026e496210eba56e66))
* archive, delete and track rewrites of sticks ([#72](https://github.com/contest-keeper/ck-hub/issues/72)) ([98a1f85](https://github.com/contest-keeper/ck-hub/commit/98a1f85d8fb734a7560485ef81d24b20f12e2cba))
* check at start that storage accepts the signed links ([#90](https://github.com/contest-keeper/ck-hub/issues/90)) ([973c0ee](https://github.com/contest-keeper/ck-hub/commit/973c0eef3ac18418d0d74d3881abff07e489cc5a))
* check sticks' submissions with the judges without naming a contest ([#125](https://github.com/contest-keeper/ck-hub/issues/125)) ([ed9e049](https://github.com/contest-keeper/ck-hub/commit/ed9e04928b9af27f1c9fd9115ab30f17c52781ea))
* compare every judge submission of a contest by id, time and code ([#112](https://github.com/contest-keeper/ck-hub/issues/112)) ([429f87d](https://github.com/contest-keeper/ck-hub/commit/429f87dcf924545cca25a26b6fef6cd77d7a183e))
* connect keeper forge with a pairing code ([#107](https://github.com/contest-keeper/ck-hub/issues/107)) ([5698155](https://github.com/contest-keeper/ck-hub/commit/5698155fdf88cb9141fcbade5ba28435ca630492))
* flag a stick heard from two places at once ([#79](https://github.com/contest-keeper/ck-hub/issues/79)) ([1550745](https://github.com/contest-keeper/ck-hub/commit/15507457c9888ce55b7b248dbd87fb026d06822b))
* flag sticks whose submissions disagree with the judge, and drop the code comparison ([#113](https://github.com/contest-keeper/ck-hub/issues/113)) ([25ce70a](https://github.com/contest-keeper/ck-hub/commit/25ce70af2e994a4ed1e987eea92089121bfe18f9))
* follow codeforces contests and match submissions ([#34](https://github.com/contest-keeper/ck-hub/issues/34)) ([42ec2e7](https://github.com/contest-keeper/ck-hub/commit/42ec2e7190576356241ad290db2090937736d784))
* follow vjudge contests and match the sticks' vjudge submits by run id and the judge's time ([#120](https://github.com/contest-keeper/ck-hub/issues/120)) ([b592314](https://github.com/contest-keeper/ck-hub/commit/b59231433816062534d759e1e556ef1a2b7d5162))
* group sticks into contests with rounds, watchers and editable profiles ([#136](https://github.com/contest-keeper/ck-hub/issues/136)) ([6369cc8](https://github.com/contest-keeper/ck-hub/commit/6369cc84c253e9c254b25d515dc91c7a927de282))
* invite people, list members and let staff make organizations ([#32](https://github.com/contest-keeper/ck-hub/issues/32)) ([e8cb433](https://github.com/contest-keeper/ck-hub/commit/e8cb433de47ef55c11c82e306ab1444101640bae))
* keep contest profiles for the organization ([#37](https://github.com/contest-keeper/ck-hub/issues/37)) ([5f8835b](https://github.com/contest-keeper/ck-hub/commit/5f8835b2eb63836f6d2d6b496074c87120b5f525))
* keep sticks' reports in a queue while the hub cannot take them ([#128](https://github.com/contest-keeper/ck-hub/issues/128)) ([ef97895](https://github.com/contest-keeper/ck-hub/commit/ef9789557228c5fb5ba205d69671e56fa9ba37db))
* keep the hash of each judge submission's source once the contest is over ([#109](https://github.com/contest-keeper/ck-hub/issues/109)) ([c6205de](https://github.com/contest-keeper/ck-hub/commit/c6205deac973912a3d638bac55f71ccd24eb8fef))
* keep the hub's data in PostgreSQL ([#8](https://github.com/contest-keeper/ck-hub/issues/8)) ([43deb25](https://github.com/contest-keeper/ck-hub/commit/43deb25214807e94dc521155921e3e2b22504be8))
* keep the Wi-Fi password of a profile encrypted ([#127](https://github.com/contest-keeper/ck-hub/issues/127)) ([969df45](https://github.com/contest-keeper/ck-hub/commit/969df4504656e82d88db02bac0acf1a77db0b2b3))
* make stick enrolment recoverable ([023f53c](https://github.com/contest-keeper/ck-hub/commit/023f53c945844e7e415f6c24a583ca090e301049))
* make the Hub page responsive on phones and tablets ([#115](https://github.com/contest-keeper/ck-hub/issues/115)) ([c029b46](https://github.com/contest-keeper/ck-hub/commit/c029b46d27519ae8a3b6802bfa1a440392417e5c))
* move the hub store to cosmos db ([#138](https://github.com/contest-keeper/ck-hub/issues/138)) ([865db76](https://github.com/contest-keeper/ck-hub/commit/865db7614a237a40a79c8aff6a9844a29fad1dd3))
* open stick details in a pop-up from the whole row ([#126](https://github.com/contest-keeper/ck-hub/issues/126)) ([c0d7466](https://github.com/contest-keeper/ck-hub/commit/c0d74668554bd9ec871ca0eb0fb406a7f79fe104))
* pass the registry pull token to the deploy ([#19](https://github.com/contest-keeper/ck-hub/issues/19)) ([bd03e55](https://github.com/contest-keeper/ck-hub/commit/bd03e5506fb6ee9466e7d0a07229524deb45f2c0))
* pre-register unactivated sticks and redesign sticks dashboard ([#121](https://github.com/contest-keeper/ck-hub/issues/121)) ([e641f80](https://github.com/contest-keeper/ck-hub/commit/e641f80147e6aee3594e9327380b8bbe8023b8f3))
* receive chained events and show the current user and warnings ([#6](https://github.com/contest-keeper/ck-hub/issues/6)) ([ee9f718](https://github.com/contest-keeper/ck-hub/commit/ee9f718ff22e6f602388f7e495be5b3f8c7f85af))
* register sticks in the database through an admin endpoint ([#10](https://github.com/contest-keeper/ck-hub/issues/10)) ([74ac3d4](https://github.com/contest-keeper/ck-hub/commit/74ac3d4d38d5ded5b8911fd82d7fa73d6903a47b))
* run the hub as a plain database role so row-level security binds it ([#30](https://github.com/contest-keeper/ck-hub/issues/30)) ([5bf9453](https://github.com/contest-keeper/ck-hub/commit/5bf9453587804c4b4c2756e398fbdd63d25b6c63))
* scope and retire stick keys ([9922dad](https://github.com/contest-keeper/ck-hub/commit/9922dad5156909096d02d84363884fad2ba3ae5a))
* send /download/forge visitors to a short-lived link on private storage ([#20](https://github.com/contest-keeper/ck-hub/issues/20)) ([f33ace9](https://github.com/contest-keeper/ck-hub/commit/f33ace9296be02dc7f745507d7e13ad7a496f584))
* send commands to a stick through the heartbeat reply ([#54](https://github.com/contest-keeper/ck-hub/issues/54)) ([e665bb9](https://github.com/contest-keeper/ck-hub/commit/e665bb93a0868e227f40ab0292565808f4bec58f))
* send mail through azure communication services ([#29](https://github.com/contest-keeper/ck-hub/issues/29)) ([698cc9a](https://github.com/contest-keeper/ck-hub/commit/698cc9a15f2f0b0bbce5d3d5c1f7fcb1cd242a53))
* serve recordings through the hub, add a zip download and a searchable network view ([#130](https://github.com/contest-keeper/ck-hub/issues/130)) ([54188bd](https://github.com/contest-keeper/ck-hub/commit/54188bdd56c65512e5155380894837e8befa4197))
* serve the source offer of an image next to its download ([#61](https://github.com/contest-keeper/ck-hub/issues/61)) ([db1fe99](https://github.com/contest-keeper/ck-hub/commit/db1fe99170e6266279b453b4dc67092182008955))
* ship third-party licences in the hub image ([#60](https://github.com/contest-keeper/ck-hub/issues/60)) ([340a145](https://github.com/contest-keeper/ck-hub/commit/340a145a0824b01f9ed4363db9623d5fb6ce4dc4))
* show a not found page for unknown addresses ([#100](https://github.com/contest-keeper/ck-hub/issues/100)) ([57c88dc](https://github.com/contest-keeper/ck-hub/commit/57c88dc90e674c32bddbb4f845710e0f7e45bb1f))
* show keeper os images in the hub ([1702af7](https://github.com/contest-keeper/ck-hub/commit/1702af79bb8c5baa755994a5c7c87d3862ac3b12))
* show only the latest Keeper OS image per family ([91343d1](https://github.com/contest-keeper/ck-hub/commit/91343d13479c1b74bbeac3944202ccf76338716d))
* show submissions and compare them with codeforces ([#45](https://github.com/contest-keeper/ck-hub/issues/45)) ([31d2f87](https://github.com/contest-keeper/ck-hub/commit/31d2f87e4e73cb372fc9081ada0a9af68dcd4fe9))
* show the network history of a stick ([#39](https://github.com/contest-keeper/ck-hub/issues/39)) ([a2c0751](https://github.com/contest-keeper/ck-hub/commit/a2c0751233cbf99774da237b3e3e6c7b5955d0b9))
* show the submission count and the last submission of a stick ([#38](https://github.com/contest-keeper/ck-hub/issues/38)) ([434a53c](https://github.com/contest-keeper/ck-hub/commit/434a53c23eeb1fef753801a72a9c8e95d2052f05))
* show uploaded recordings on the hub page ([#59](https://github.com/contest-keeper/ck-hub/issues/59)) ([0fa2f3b](https://github.com/contest-keeper/ck-hub/commit/0fa2f3b66b6adf61699938c813cf1cfbf0fd5201))
* sign in keeper forge through the browser ([#36](https://github.com/contest-keeper/ck-hub/issues/36)) ([5dda68f](https://github.com/contest-keeper/ck-hub/commit/5dda68f3426ebd0ff04e91e7d9d911b92c4993fb))
* sign storage links with the managed identity when no account key is set ([#80](https://github.com/contest-keeper/ck-hub/issues/80)) ([3578041](https://github.com/contest-keeper/ck-hub/commit/35780411fe31221a03ccb25d1cbaccc2513f5c97))
* sign the settings of sticks ([#74](https://github.com/contest-keeper/ck-hub/issues/74)) ([2f4536f](https://github.com/contest-keeper/ck-hub/commit/2f4536f63ff1f446e81fb4f35d65403d215f3e4c))
* sign up, confirm email and reset password ([#24](https://github.com/contest-keeper/ck-hub/issues/24)) ([981962d](https://github.com/contest-keeper/ck-hub/commit/981962d6ed7f7277b2b2a1efc866030d96310375))
* streamline downloads, people, login, settings, and navigation ([#122](https://github.com/contest-keeper/ck-hub/issues/122)) ([34005bd](https://github.com/contest-keeper/ck-hub/commit/34005bdfa73826b35508f21f56ad0af8d385ad7b))
* title each Keeper OS download with its Linux name ([#103](https://github.com/contest-keeper/ck-hub/issues/103)) ([6fa6c44](https://github.com/contest-keeper/ck-hub/commit/6fa6c44a924796a7524283df1624e9da439f87f9))
* use the Contest Keeper icon as the logo ([#14](https://github.com/contest-keeper/ck-hub/issues/14)) ([f79ff69](https://github.com/contest-keeper/ck-hub/commit/f79ff698df6a13c05dd41b93ba706c147912e549))
* warn when a stick reports other settings than Forge wrote ([#73](https://github.com/contest-keeper/ck-hub/issues/73)) ([5475116](https://github.com/contest-keeper/ck-hub/commit/547511654db511b82d7ab284d1ed1d12cce01d2f))


### Bug Fixes

* accept proxied and http2 origins in the csrf guard ([#77](https://github.com/contest-keeper/ck-hub/issues/77)) ([06aa279](https://github.com/contest-keeper/ck-hub/commit/06aa279ea794891a6d0332f5e13e75fe7dbe8022))
* apply the e2e findings ([#144](https://github.com/contest-keeper/ck-hub/issues/144)) ([a62d2ba](https://github.com/contest-keeper/ck-hub/commit/a62d2baf5a8764214b0419780564330e829f10f3))
* bound login memory, validate machine number, graceful SIGTERM ([#12](https://github.com/contest-keeper/ck-hub/issues/12)) ([b5b84ba](https://github.com/contest-keeper/ck-hub/commit/b5b84ba30fd0abb6865a68af8bcc28d55709a5c1))
* count only the submissions the judge took ([#44](https://github.com/contest-keeper/ck-hub/issues/44)) ([d9935e5](https://github.com/contest-keeper/ck-hub/commit/d9935e5dbbb3b8aea7250cf7e363e1a6bc247010))
* dashboard layout on narrow screens and long names ([#99](https://github.com/contest-keeper/ck-hub/issues/99)) ([3ba7b9e](https://github.com/contest-keeper/ck-hub/commit/3ba7b9ef45e3a01f654331cfdbabd3f21272b1cf))
* harden ingest, limits and uploads from the hub audit ([#114](https://github.com/contest-keeper/ck-hub/issues/114)) ([30d0699](https://github.com/contest-keeper/ck-hub/commit/30d069974594c96af2d3e87a77e10a22b91cf9ad))
* hide closed dialogs and give the add-a-site pop-up a close button ([#155](https://github.com/contest-keeper/ck-hub/issues/155)) ([faabbec](https://github.com/contest-keeper/ck-hub/commit/faabbec646fc748b6a369212596c30e5b615d5cf))
* hide the browser's search, update and analytics requests ([#43](https://github.com/contest-keeper/ck-hub/issues/43)) ([7cda368](https://github.com/contest-keeper/ck-hub/commit/7cda368e01cbcc446e5f4624c95b8308870937e6))
* hide the login form until the session check finishes ([#117](https://github.com/contest-keeper/ck-hub/issues/117)) ([b0da7cc](https://github.com/contest-keeper/ck-hub/commit/b0da7cc18a620cb4d625336f325a0d631422e8c2))
* keep the Hub sidebar fixed while the page scrolls ([#118](https://github.com/contest-keeper/ck-hub/issues/118)) ([07db5dc](https://github.com/contest-keeper/ck-hub/commit/07db5dcfeca3eefe0ac49c1ab0a6e4588c34bc9f))
* keep the stick details pop-up hidden until a stick is opened ([#129](https://github.com/contest-keeper/ck-hub/issues/129)) ([557e783](https://github.com/contest-keeper/ck-hub/commit/557e783e68f0964229799405a1ea701fbf69d04a))
* let an admin type the forge code at /code and simplify the downloads page ([#148](https://github.com/contest-keeper/ck-hub/issues/148)) ([be8b795](https://github.com/contest-keeper/ck-hub/commit/be8b79518b426268b93e069c3a6399a8ec109437))
* list only the useful requests in the network history ([#42](https://github.com/contest-keeper/ck-hub/issues/42)) ([60234ed](https://github.com/contest-keeper/ck-hub/commit/60234ed3cdda9eb513b982ddd245850f39ef7c0c))
* match the hub classic look to keeper forge ([#135](https://github.com/contest-keeper/ck-hub/issues/135)) ([de0662e](https://github.com/contest-keeper/ck-hub/commit/de0662e13df0898345fae4a5ffc70b7aadc078da))
* meet contrast, focus and touch-target limits on the hub pages ([#108](https://github.com/contest-keeper/ck-hub/issues/108)) ([187f5f2](https://github.com/contest-keeper/ck-hub/commit/187f5f25bdcc7bc60b33bc31f9fd4671a82a20a2))
* name the wrong field in a bad registration and warn when the Hub knows no stick ([#11](https://github.com/contest-keeper/ck-hub/issues/11)) ([3a54f71](https://github.com/contest-keeper/ck-hub/commit/3a54f716b3b949db4f4129f29cc794b041ae8c9e))
* read escaped queue properties and queue reports a stopped hub does not take ([#132](https://github.com/contest-keeper/ck-hub/issues/132)) ([f50cd11](https://github.com/contest-keeper/ck-hub/commit/f50cd1111fcf58015c42c052a3ee59e43cde99c0))
* record heartbeats atomically and reuse idle connections ([#71](https://github.com/contest-keeper/ck-hub/issues/71)) ([12510bc](https://github.com/contest-keeper/ck-hub/commit/12510bc09490e24355b59fc80efdc1118e0bbbe0))
* refuse cross-origin and non-json state-changing requests ([#76](https://github.com/contest-keeper/ck-hub/issues/76)) ([2c41447](https://github.com/contest-keeper/ck-hub/commit/2c41447abd8bf63c674c253d7e175702f5378dd9))
* restyle the classic look and the appearance panel ([#145](https://github.com/contest-keeper/ck-hub/issues/145)) ([9796f7b](https://github.com/contest-keeper/ck-hub/commit/9796f7b79ede3a9d0daff9f9351bc6047dc29ebe))
* run the startup database check off the async threads ([#26](https://github.com/contest-keeper/ck-hub/issues/26)) ([84df356](https://github.com/contest-keeper/ck-hub/commit/84df356bb2ab66cb14c355761c0c8276d0b56510))
* show the appearance settings as a centered pop-up ([#134](https://github.com/contest-keeper/ck-hub/issues/134)) ([cc9c479](https://github.com/contest-keeper/ck-hub/commit/cc9c47950cdbb18440442510a2d0b36e82202422))
* show the hub's plain-text error on the login form ([#137](https://github.com/contest-keeper/ck-hub/issues/137)) ([b60fed8](https://github.com/contest-keeper/ck-hub/commit/b60fed804c24c3b261f4b2d3f6c40c0f1b3684dd))
* split the hub overview into sticks, contests and profiles pages ([#146](https://github.com/contest-keeper/ck-hub/issues/146)) ([3c45016](https://github.com/contest-keeper/ck-hub/commit/3c450169f4484cd3e4f0b2f462d175b835d9f2c6))
* stream answers through the proxy so recordings download whole ([#133](https://github.com/contest-keeper/ck-hub/issues/133)) ([28f9c60](https://github.com/contest-keeper/ck-hub/commit/28f9c60ba7fa30ffc7d7f27c3983b8821268c1ef))


### Performance Improvements

* keep prepared statements per connection and use three round trips per call ([#66](https://github.com/contest-keeper/ck-hub/issues/66)) ([5aef99e](https://github.com/contest-keeper/ck-hub/commit/5aef99e3a8cc7bfcc02183d6fa91c2f7f4f07925))
* use a database connection pool and per-stick locks ([#63](https://github.com/contest-keeper/ck-hub/issues/63)) ([d67d522](https://github.com/contest-keeper/ck-hub/commit/d67d5221a7e8252e1535f9d91125dd7fbeff975b))

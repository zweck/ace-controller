# Try ACE Practice on Linux

Open **ACE Practice**, send a message and refresh the chat. The launcher includes ACE and a fixed reply. You don’t need an AI account, phone, installer or running ACE service.

## Before opening

Use a Linux desktop with a native installation of **Chromium, Brave or Google Chrome**. The x86-64 build targets glibc 2.39 or newer. The launcher opens a separate browser window with a temporary profile. Keep personal information and real work out of the trial.

Verify the archive’s `.sha256` checksum (`sha256sum -c ace-practice-linux-x86_64.tar.gz.sha256`) before extracting.

## Try one chat

1. Extract **ace-practice-linux-x86_64.tar.gz**. Open the extracted folder and double-click **ACE Practice** (or run `./ACE\ Practice` from a terminal). Choose **Run** if prompted.
2. Look for **Live** and **Practice**. Type `Hello ACE` and press Enter. You should see **ACE practice is ready.** Every message gets the same reply.
3. Select **Refresh chat**. Check that both messages are still there.
4. Select **End practice** or close the practice window. Give it a few seconds to stop and delete the chat, empty project and temporary browser profile. Open it again to confirm it starts empty.

You can keep the launcher for another try or delete the extracted folder and archive. Your normal ACE and browser folders are left untouched.

## If something goes wrong

- If your file manager won’t launch the file, check **Properties → Permissions → Allow executing file as program**. Some desktops require **Run as a program** from the right-click menu.
- If the window never opens or closes immediately, check the browser and Linux requirements above. Confined browser packages such as Snap or Flatpak may be unable to open the temporary profile.
- If you see a login, device pairing, permission prompt, real agent or old chat, close the window and open a bug report. A forced shutdown or power loss can leave a temporary `/tmp/ace-practice-*` folder behind.

## How full ACE differs

**Real agents in normal ACE default to Don’t ask.** Depending on the provider and host rules, they can run commands, use the network and change files beyond the project without further approval. You can choose **Ask** or an available restriction in agent settings. Practice only offers the local fixed reply.

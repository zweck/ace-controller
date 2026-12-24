# Try ACE Practice on Linux

Open **ACE Practice**, send a message and refresh the chat. The launcher includes ACE and a fixed reply. You don’t need an AI account, phone, installer or running ACE service.

## Before opening

Use your own Linux desktop with a native installation of **Chromium, Brave or Google Chrome**. The x86-64 build needs glibc 2.39 or newer. The launcher opens a separate browser window with a temporary profile. Keep personal information and real work out of the trial.

Check the private archive’s SHA-256 against the value you received separately from the maintainer. You can use your file manager’s checksum tool. If the value is missing or different, stop and contact the maintainer.

## Try one chat

1. Extract **ace-practice-linux-x86_64.tar.gz**. Open the extracted folder and double-click **ACE Practice**. Choose **Run** if prompted.
2. Look for **Live** and **Practice**. Type `Hello ACE` and press Enter. You should see **ACE practice is ready.** Every message gets the same reply.
3. Select **Refresh chat**. Check that both messages are still there.
4. Select **End practice** or close the practice window. Give it a few seconds to stop and delete the chat, empty project and temporary browser profile. Open it again to confirm it starts empty.

You can keep the launcher for another try or delete the extracted folder and archive. Leave your usual ACE and browser folders alone.

## If something goes wrong

- If your file manager won’t launch the verified file, check **Properties → Permissions → Allow executing file as program**. Some desktops require **Run as a program** from the right-click menu.
- If the window never opens or closes immediately, check the browser and Linux requirements above. Confined browser packages such as Snap or Flatpak may be unable to open the temporary profile. Leave browser security and network settings alone.
- If you see a login, device pairing, permission prompt, real agent or old chat, close the window and report it. A forced shutdown or power loss can leave a private folder under `/tmp`. Ask the maintainer before removing unfamiliar files.

Reply privately with your Linux distribution, browser, whether the chat survived refresh, whether the next launch started empty and the first confusing step. Leave out paths, screenshots, links, account information and chat contents.

## How full ACE differs

**Real agents in normal ACE default to Don’t ask.** Depending on the provider and host rules, they can run commands, use the network and change files beyond the project without further approval. You can choose **Ask** or an available restriction in agent settings. Practice only offers the local fixed reply.

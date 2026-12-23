# Creating and editing agents

**Agents** in a project's sidebar lists the agents its chats and workflows can use. You can make
new ones there, change the project's own, and see what instructions Bruk will start each with. You
don't need to have a provider installed, and nothing you do here is sent anywhere.

The list has three parts:

- **This project** has the agents in `.agents/bruk/agents/`. Select one and choose **Edit**.
- **Built-in** has Bruk's.
- **Modules and definition packs** has those that come from elsewhere.

You can look at the built-in, module and pack agents but not change them. To build on one, select it
and choose **New Agent on This Base**. An agent that didn't load is named at the top with the reason.

## Editing an agent

Choose **New Agent**, or select one of the project's agents and choose **Edit**. The fields are the
ones in the agent's [file](definitions.md#agents). Under a setting Bruk says where its value comes
from:

- **Set here** means this agent's file sets it.
- **From** and an agent's name means a base gives it.
- When both set it, the base **controls** it. A base's setting stands, and an agent only fills in
  what its bases leave open.
- **Not set** says what happens instead, such as the project's default provider.

Skills, files, subagents, tools and MCP servers from a base come before the agent's own and can't be
removed here. Something the agent names that isn't in the project now is kept and marked **Not in
this project now**. You can save other changes without removing it. Pick a model from those the
provider listed when it was last checked, or type its name.

A new agent's **ID** follows its name until you type one. It's the name of the agent's file, and
workflows and other agents refer to it, so it can't be changed after the first save. To rename an
agent, make a new one.

**Save** writes the file in your checkout. It keeps the order, the comments and any keys Bruk doesn't
know, and changes only what you changed. New chats and new runs use the saved agent. Runs that have
started keep what they started with. A problem that would leave the agent unusable is shown at its
field and keeps it from being saved.

You can leave the editor with unsaved changes. Bruk keeps them until you save, discard them or quit,
and marks the agent **Unsaved** in the list. **Cancel** asks before it discards anything.

If the file changes on disk while you have unsaved changes, Bruk keeps yours and asks. **Put My
Changes on Top** keeps both: what you changed goes over the new file. **Use the File** drops your
changes. If the file was deleted, **Keep as a New Agent** lets you save it again. Without unsaved
changes the editor follows the file.

In the instructions, Tab goes to the next field. Use ⌘] and ⌘[ to indent.

## Including files

Under **Included files**, type a path from the project folder or choose a file to add its text to the
instructions. See [Included files](definitions.md#included-files) for the order and limits. A path or
a link in the instructions themselves stays as it's written, and Bruk doesn't read it.

Each file shows about how many tokens it adds, or why it can't be included. Removing one from the list
doesn't delete the file.

## The Context estimate

The button at the top shows about how many tokens the instructions have, whether or not anything is
saved. Choose it to open the **Context** panel, which shows where they come from: this agent, its
bases, included files, skills and the list of the repository's skills. Under each, the largest comes
first. Choose one to see its text in the preview.

Bruk counts on your Mac with the `o200k_base` encoding. It's an estimate of the instructions Bruk
gives the agent when it starts, and nothing else. The provider's model can count differently, and
messages, tool calls and results add more later. The panel lists what isn't counted:

- instruction files the provider reads itself, such as `AGENTS.md` and `CLAUDE.md`
- the text of repository skills, which the agent reads when it needs them
- subagents' instructions
- the provider's own prompt, and the descriptions of its tools and of MCP servers

The estimate follows what you type, and changes to the included files, skills and bases. If you turned
off [automatic reloading](definitions.md#reloading-definitions), choose **Refresh**. **Incomplete**
means something the agent names is missing. It's named under its kind and isn't in the total.

Set an **Instruction budget** to compare the estimate with a number of your own. It's for all the
project's agents and is kept in Bruk, not in the repository. Going over it shows a warning, and you
can still save. It isn't a model's limit, and Bruk doesn't guess one.

For what a running chat uses, see [Context window](../chats/README.md#context-window).

## Previewing the instructions

**Preview** shows the instructions put together as a new chat or step would get them: the bases'
text, the agent's own, the included files, then the skills. You can select and copy from it but not
change it. **Back to Editing** returns to the fields as you left them.

## Showing tokens

Turn on **Show tokens** above the instructions or the preview to see where each token starts and ends.
Tokens get a darker and a lighter background in turn. The text itself doesn't change: it wraps, copies
and saves as before. A selection covers the backgrounds.

The line below the text describes the token at the caret with its number, its ID in `o200k_base` and
its place. With a selection it says how many tokens the selection touches. The arrows beside it go
from token to token. Some characters, such as many emoji, take several tokens. Those are drawn as one,
and the line gives all their IDs.

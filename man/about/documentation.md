# Reading and searching the manual

Choose **Help › Documentation** to open the manual alongside your work. You can also press
⌘K and type `docs` in the command palette. The manual comes with your version of Bruk. You can
read, search and copy from it offline, even during setup, without a project or an agent.

## Finding a topic

In Contents, click a topic to read its overview. Click the arrow beside it to show or hide
its pages. With the keyboard, Tab to Contents and use Up and Down to read topics. Right
expands a topic or moves to its first page. Left collapses it or moves to its parent.

**Using Bruk** covers everyday tasks, including managing modules. **Building on Bruk**
covers writing modules. **Modules** lists help from installed modules, one entry per module.
Pages and search results from a module name it. Contents and search change as soon as you
install, update or remove a module. If a module's page you have open or in your history goes
away, the reader says so and offers **Return to the Manual**. Use **On this page** to jump to
a heading in the current article.

**Help › Workflow Reference** opens [Authoring a workflow](../workflows/statecharts.md).
**Help › Module API** takes you to [Writing a module](../modules/README.md#writing-a-module).

## Searching the manual

With Documentation in front, press ⌘F. Try typing `intake settings`. Click a result or use
the Up and Down arrows and press Return. The page opens at the matching heading. Your results
stay on the left so you can compare passages. Choose **Show more results** for more matches.
Clear the field or press Escape to see the current topic in Contents.

For example, search for `How do I retry a failed check?` to compare
[Retry Step](../workflows/README.md#retry-step-on-a-failed-run), a decision you make after a
failure, with [Failure and bounded retries](../workflows/statecharts.md#failure-and-bounded-retries),
where the workflow retries automatically. Hover over the YAML example and use its copy button
to copy the complete block. You can also select text and press ⌘C. Examples never run here.

Follow a manual link to read another passage in the same window. Links outside the manual stay
closed. **Back** returns to your previous reading position and **Forward** retraces your steps.
Close Documentation with ⌘W to return to your work. Bruk remembers your place and search until
you quit the app.

## Sharing a reference

Choose **Copy Reference** to share the page you opened. To point to a specific passage, first
choose its heading from **On this page** or open a search result. Here is the reference for the automatic
retry section.

`bruk://manual/workflows/statecharts#failure-and-bounded-retries`

When an [agent](../agents/bruk-help.md) gives you a reference, press ⌘F in Documentation,
paste it and press Return. If the page or heading isn't in your installed version, press
Escape to resume browsing.

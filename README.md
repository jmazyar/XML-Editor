<h1 align="center"><img src="assets/app_icon.png" width="40" align="absmiddle" alt=""> XML Editor</h1>

<p align="center">
  Opens and edits very large XML files as tables, and compares very large files of any text format.<br>
  One file, no installer, and nothing left behind on the computer.
</p>

<p align="center">
  <a href="https://github.com/jmazyar/XML-Editor/releases/latest"><img alt="Latest release" src="https://img.shields.io/github/release-date/jmazyar/XML-Editor?label=latest%20release"></a>
  <a href="https://github.com/jmazyar/XML-Editor/releases"><img alt="Downloads" src="https://img.shields.io/github/downloads/jmazyar/XML-Editor/total?label=downloads&color=brightgreen"></a>
  <a href="https://www.rust-lang.org/"><img alt="Built with Rust" src="https://img.shields.io/badge/built%20with-Rust-CE422B?logo=rust&logoColor=white"></a>
  <a href="https://www.egui.rs/"><img alt="Built with egui" src="https://img.shields.io/badge/built%20with-egui-4B6EAF"></a>
</p>

<p align="center">
  <a href="#download"><img alt="Download" height="50" src="https://img.shields.io/badge/%E2%AC%87%20Download-16A34A?style=for-the-badge&logo=github&logoColor=white"></a>
</p>

<p align="center">
  <a href="https://github.com/sponsors/jmazyar"><img alt="Sponsor" src="https://img.shields.io/badge/Sponsor-EA4AAA?style=for-the-badge&logo=githubsponsors&logoColor=white"></a>
  <a href="https://paypal.me/JMazyar"><img alt="Donate with PayPal" src="https://img.shields.io/badge/PayPal-003087?style=for-the-badge&logo=paypal&logoColor=white"></a>
</p>

<p align="center">
  <img alt="Countries as a table, with their cities and states as tables inside of the rows" src="docs/screenshots/table.png" width="900">
</p>

> [!NOTE]
> This is an early version. Keep a copy of important files, or turn on **File → Keep the old file as .bak**.

## Contents

- [Features](#features)
- [Download](#download)
- [Updating](#updating)
- [Opening a file](#opening-a-file)
- [Working with tables](#working-with-tables)
- [Editing and saving](#editing-and-saving)
- [Finding and replacing](#finding-and-replacing)
- [Working on all rows](#working-on-all-rows)
- [Comparing two files](#comparing-two-files)
- [Keyboard shortcuts](#keyboard-shortcuts)
- [Good to know](#good-to-know)

## Features

- **Made for huge files.** A file is never loaded whole, so there is no fixed size limit. Files of 20 GB, 100 GB, or more need little memory, and time that depends on the disk. The first rows appear while the rest is still being read.
- **XML as tables.** Each record is a row. Its attributes and elements are the columns.
- **Tables inside tables.** Open nested elements right in their row, or as a table of their own, as deep as the file goes.
- **Editing with undo.** Change values, and add, copy, or delete rows. Changes are marked in color until you save.
- **Safe saving.** The new file is written completely before it replaces the old one.
- **Search by path**, as in XPath, and **checking against XSD schemas**, at any size.
- **Tools for whole tables.** Find and replace, sort, filter, remove duplicates, rename or add columns, split and join files, and export to CSV or JSON, all without loading the file.
- **Fast comparison** of two files of any size: XML, text, CSV, JSON, logs, and more. Copy differences from one file to the other, or edit them.
- **Updates only when you ask.** **Help → About** checks for a newer build and installs it with one click.
- **Portable.** No installer, and no list of recent files. If you want, the settings are kept in one file next to the app.
- Light and dark colors that follow your system, or one of seven styles, such as blue, green, warm, and high contrast.

## Download

| System | Download | For |
| --- | --- | --- |
| **Windows 10 and 11** | [x64](https://github.com/jmazyar/XML-Editor/releases/latest/download/xml-editor-windows-x64.exe) | Most Windows PCs |
| **Windows 11 on ARM** | [ARM64](https://github.com/jmazyar/XML-Editor/releases/latest/download/xml-editor-windows-arm64.exe) | Surface Pro X and other ARM devices |
| **Linux** | [x64](https://github.com/jmazyar/XML-Editor/releases/latest/download/xml-editor-linux-x64.tar.gz) | Most Linux PCs |
| **Linux on ARM** | [ARM64](https://github.com/jmazyar/XML-Editor/releases/latest/download/xml-editor-linux-arm64.tar.gz) | Raspberry Pi 4 and later, ARM laptops |
| **macOS 11 and later** | [Universal](https://github.com/jmazyar/XML-Editor/releases/latest/download/xml-editor-macos-universal.zip) | Apple silicon and Intel Macs |

The links always give the newest files. If one does not work, the [newest release](https://github.com/jmazyar/XML-Editor/releases/latest) has no file for that system.

- **Windows:** open the downloaded file. If SmartScreen shows a warning, because the file is new and unsigned, choose **More info**, then **Run anyway**.
- **Linux:** extract the archive and run `./xml-editor`.
- **macOS:** extract the ZIP file. The first time, Control-click the app and choose **Open**.

## Updating

Choose **Help → About**, then **Check for updates**. If there is a newer build, **Update** downloads it, checks that it arrived complete, and puts it in place of the app. **Restart now** opens the new one with the same file, and asks first if there are unsaved changes.

- The app never goes online by itself, only when you choose one of these buttons or open a link.
- The folder of the app must be writable.
- The check uses `curl`, which is part of Windows, macOS, and most Linux systems. Without it, download the new file from the table above.

## Opening a file

Choose **File → Open**, or drop a file on the window. You can also start the app with the path of a file. To start in light or dark colors once, put `--light` or `--dark` before it.

The app looks for the main table of the file and shows it at once. The bar at the bottom counts the rows while it reads the rest. You can scroll and open rows in the meantime.

## Working with tables

- **Columns:** `name` is an element, `@name` an attribute of the row, `name/@attribute` an attribute of an element in the row, and `#text` the row's own text. New columns are added when you reach rows that have them. Drag the edge of a column's name to change its width.
- **Nested elements** are shown as a small **+** box with the number of elements inside. **3 ×** means that the row has three elements of that name.
- **Open them in the row** with a click on the box, or with **Space**. **View → Open all nested elements in the rows** does it for the whole table, at every level. Each element shows up to 50 rows in place.
- **Open one as a table** with a double-click beside the box, or with **Enter**.
- **The path** above the table shows where you are, such as `shop › orders › order`. Click any part of it to go there.
- **Any row** opens as a table with a double-click on its **Element** column.
- **Copy** the selected value with **Ctrl+C**, or from the menu of the right mouse button.
- **Go → Go to row** jumps to a row by its number.

## Editing and saving

- **Change a value:** select it and type, or press **F2** or double-click it to edit what is there. **Enter** takes the value over and goes down, **Tab** goes to the right, and **Esc** cancels. Long text opens in a window of its own.
- **Cut, copy, paste, and select all** are also in the menu of the right mouse button, in every text field.
- **Fill an empty cell** by typing in it. The app adds the element or attribute to that row. An element of the form `<row/>` can only get attributes or text this way.
- **Rows:** insert, duplicate, or delete the selected row from the **Edit** menu or the menu of the right mouse button. Deleted rows stay visible, crossed out, until you save, and you can bring them back.
- **Colors:** orange cells were changed, green rows are new, and red rows will be deleted.
- Special letters such as `&` and `<` are written correctly for you. Everything you did not change stays exactly as it was in the file.
- **Values inside of opened elements** are changed in the same way, right where they are. The arrow keys go from one to the next. To add or delete rows there, open the element as a table.
- Values that contain other elements or comments are edited by opening them as a table.

**Save** writes a complete new file beside the old one, and only then puts it in its place. If the disk is full or the power fails before that, the old file is still intact. This needs free space of about the size of the file. If another program changed the file in the meantime, the app does not overwrite it.

## Finding and replacing

- **Edit → Find** looks for a text in all values of the current table, including nested elements, from the selected row on. **F3** goes to the next row with a match, and starts again at the top after the last one. It searches the file as it was last saved.
- **Edit → Replace** changes a text in all columns or in one. The names of elements and attributes are never touched.

- **Edit → Find by path** looks through the whole file for elements at any depth, written as in XPath, and opens the table they are in. **F3** goes on to the next one.

| Path | Finds |
| --- | --- |
| `//order` | Every `order`, at any depth |
| `/shop/orders/order[3]` | The third one, from the root element |
| `//order[@id='7']` | Those with this attribute |
| `//order[city='Linz' and total>100]` | Those with these values |
| `//order[contains(city, 'burg')]/@id` | The `id` of those with a part of a text. `starts-with` works too. |
| `/shop/*/order[note]` | Those with a `note`, in any element |

Prefixes of names can be left out. Conditions look at the first 256 KB of an element. Other parts of XPath, such as `or`, `..`, and functions, are not supported.

Without **Match capital letters**, small and capital letters count as the same, in any language.

## Working on all rows

The **Tools** menu works on every row of the table that is shown. To work on a nested table, open it first.

| Tool | What it does |
| --- | --- |
| **Check the XML** | Finds the first mistake, such as tags that do not match, and shows where it is |
| **Check against a schema (XSD)** | Lists the first 100 places where the file does not fit an XSD schema: elements, their order and number, attributes, and values |
| **Sort rows** | By any column. Numbers are sorted as numbers, and rows without a value go first. |
| **Keep or remove rows** | Those where a column contains or equals a text, is more or less than a number, or is not empty |
| **Remove duplicates** | Keeps the first of the rows that agree in a column, or in everything |
| **Add or fill a column** | Gives a value to the rows that lack it, or to all of them |
| **Rename**, **Remove a column** | Elements, attributes, or the rows themselves |
| **Split into files** | With a number of rows in each. Every file is complete XML. |
| **Add rows of other files** | Joins files of the same kind |
| **Export as CSV** or **JSON** | For Excel, databases, and scripts |

Each tool, and **Replace**, asks for the name of a new file and leaves the open one alone, unless you choose the same name. Changes that you did not save yet are included in the new file.

The schema check covers XSD 1.0, apart from uniqueness and references (`key`, `keyref`, `unique`, `ID`). If a schema uses these or something else that is not checked, the result says so. Only schema files on your computer are read.

**Undo** does not cover these tools, so keep the original until you have looked at the result. Sorting needs free disk space of up to twice the size of the file. Removing duplicates needs memory for every different row, about 40 MB for a million.

## Comparing two files

<p align="center">
  <img alt="Two files compared side by side" src="docs/screenshots/compare.png" width="900">
</p>

Drop two files on the window together, or choose **Tools → Compare files** and pick them. Then choose **Compare**.

- The list shows every difference with its line numbers. You can look at the first ones while the comparison is still running.
- Below it, both files are shown side by side. Green lines were added, red lines were removed, and in changed lines the part that differs is marked.
- **Ignore spaces at line ends and starts, and line break types** treats lines as equal when only their indentation or line breaks differ.
- XML without line breaks is compared tag by tag.

Select a difference to change one of the files there:

- **Copy left to right** or **Copy right to left** takes over what the other file has. Differences of any size can be copied, and the buttons for all of them work once the comparison is complete.
- **Edit left** or **Edit right** opens the text of the difference, up to 1 MB.
- **Left in table** or **Right in table** opens the file as a table at that place.

Nothing is written until you choose **Save**. Both files are saved in the same safe way, and then compared again.

Files are compared line by line, in order. If the same records are in a different order in the two files, they are shown as differences. Sort both files by the same column first, such as `@id`, with **Tools → Sort rows**.

To start a comparison from a script or a shortcut, use `xml-editor --compare left.xml right.xml`.

## Keyboard shortcuts

On macOS, use **Cmd** instead of **Ctrl**, and **Option** instead of **Alt**.

| Keys | Action |
| --- | --- |
| **Ctrl+O** | Open a file |
| **Ctrl+D** | Compare files |
| **Ctrl+G** | Go to a row |
| **Ctrl+F**, **F3** | Find, find the next one |
| **Ctrl+Shift+F** | Find by path |
| **Ctrl+H** | Replace |
| **Ctrl+S**, **Ctrl+Shift+S** | Save, save under another name |
| **Ctrl+Z**, **Ctrl+Y** | Undo, redo |
| **Ctrl+C**, **Ctrl+X**, **Ctrl+V** | Copy, cut, or paste a value |
| **F2** | Edit the selected value |
| **Delete** | Empty the selected value |
| **Ctrl+I** | Insert a row below |
| **Ctrl+Shift+D** | Duplicate the row |
| **Ctrl+Delete** | Delete the row, or bring it back |
| **F5** | Read the file again |
| **F1** | About, and updates |
| **Space** | Open or close the selected element in its row |
| **Ctrl+E** | Open or close all nested elements in the rows |
| **Enter** | Open the selected element as a table |
| **Alt+Up** | Go to the outer table |
| Arrows, **Page Up**, **Page Down**, **Home**, **End** | Move through the rows |
| **F8**, **Shift+F8** | Next and previous difference |

## Good to know

- File and folder names can be in any language, such as `Größe.xml` or `订单.xml`. So can the text in a file, as long as your system has a font for it.
- Reading a whole file takes as long as the disk needs for it. An SSD makes a big difference.
- UTF-8 and ASCII files can be opened as tables, and so can those in the ISO-8859, Windows-125x, and KOI8 encodings. For a UTF-16 file, the app offers to make a copy in UTF-8.
- Of a single row or difference that is very large, only the first part is shown. Such a row can be deleted, but not copied.
- If another program changes the open file, press **F5** to read it again.
- The app itself writes nothing but the files you save, unless you turn on **File → Keep the settings next to the app**. Then it keeps the color style, the choices for old files and nested elements, and that of ignoring spaces in `xml-editor.ini`. File names are never in it. Turn it off to remove the file.
- The app keeps no history. The system may still keep its own records of the programs you run, and graphics drivers may keep a cache.

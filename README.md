# FileSearcher

[Русский](#русский) | [English](#english) | [Polski](#polski) | [Italiano](#italiano)

---

## Русский

Быстрый кроссплатформенный (Windows / Linux) десктопный поисковик по исходному коду, офисным документам и архивам на базе **Rust**, **Tantivy** и **egui**.

### Основные возможности
* **Мульти-индексы (`.search_index/<имя>/`):**
  * Создание нескольких независимых профилей индексов (каждый хранит свои папки, расширения и настройки в `meta.cfg`).
  * Поиск и обновление сразу по всем отмеченным галочками индексам.
  * **Объединение индексов:** сливает папки и расширения активных профилей в один общий индекс (`имя1_имя2`) с предложением удалить исходные.
* **Умная и быстрая индексация:**
  * Потоковый обход каталогов и параллельная индексация (`rayon`).
  * **Инкрементальное обновление:** отслеживает время модификации файлов (`mtime`) и перечитывает только новые или изменённые файлы и архивы.
  * **Интерактивное дерево папок:** выбор целых дисков или отдельных ветвей с каскадными чекбоксами и фильтром по именам папок.
  * **Фильтр бинарников:** при пустой маске расширений или `*` автоматически отсекает исполняемые и бинарные файлы (`.exe`, `.dll`, изображения, базы данных).
* **Поддерживаемые форматы:**
  * **Исходный код и текст:** любые текстовые форматы (`UTF-8` и `Windows-1251`).
  * **Документы:** `.pdf`, Word (`.docx`), Excel / OpenOffice (`.xlsx`, `.xls`, `.ods`, `.xlsm`, `.xlsb`).
  * **Архивы:** `.zip`, `.7z`, `.tar`, `.tar.gz` / `.tgz`, `.rar` (включая вложенные в архивы документы и исходники, с отображением виртуального пути `архив::файл`).
* **Гибкий поиск и предпросмотр:**
  * **Мгновенный режим:** выводит список файлов за миллисекунды, а конкретные строки подгружает при раскрытии файла.
  * **Фильтр результатов по маске:** мгновенная фильтрация найденных файлов по имени или пути (`*.cpp, *test*, !*.bak`).
  * **Режимы:** учёт регистра (`Aa`), слово целиком (`W`), регулярные выражения (`.*`), история запросов.
  * Встроенный просмотрщик с подсветкой совпадений и автопрокруткой к нужной строке.

### Операторы поиска
* `"точная фраза"` — поиск фразы целиком.
* `слово1 слово2` — оба слова должны присутствовать в файле (`AND`).
* `слово1 OR слово2` — хотя бы одно из слов.
* `-слово` или `NOT слово` — исключить файлы, содержащие слово.
* `префикс*` — поиск по маске.

---

## English

Fast cross-platform (Windows / Linux) desktop search engine for source code, office documents, and archives built with **Rust**, **Tantivy**, and **egui**.

### Key Features
* **Multi-Index Management (`.search_index/<name>/`):**
  * Create multiple independent index profiles (each stores its own folders, extensions, and settings in `meta.cfg`).
  * Search and update across all checked (active) indexes simultaneously.
  * **Merge Indexes:** combine folders and extensions of active profiles into a single index (`name1_name2`) with an option to remove source indexes.
* **Fast Incremental Indexing:**
  * Streaming directory traversal and multi-threaded indexing (`rayon`).
  * **Incremental updates:** tracks file modification times (`mtime`) and re-reads only new or modified files and archives.
  * **Interactive Folder Tree:** select entire drives or specific subdirectories with cascading checkboxes and folder name filtering.
  * **Binary Filter:** automatically skips executables, images, and binary files when no extension filter (`*`) is set.
* **Supported Formats:**
  * **Code & Plain Text:** any text files (`UTF-8` and `Windows-1251`).
  * **Documents:** `.pdf`, Word (`.docx`), Excel / OpenOffice (`.xlsx`, `.xls`, `.ods`, `.xlsm`, `.xlsb`).
  * **Archives:** `.zip`, `.7z`, `.tar`, `.tar.gz` / `.tgz`, `.rar` (including documents inside archives via virtual paths `archive::file`).
* **Search & Preview:**
  * **Instant (Lazy) Mode:** lists matching files in milliseconds and loads matching lines on click.
  * **Live Result Filter:** filter found files by wildcard or exclusion mask (`*.cpp, *test*, !*.bak`).
  * Case-sensitive (`Aa`), whole word (`W`), Regular Expressions (`.*`), and search history.
  * Built-in file viewer with match highlighting and auto-scroll.

### Search Operators
* `"exact phrase"` — match an exact phrase.
* `word1 word2` — both words must appear in the file (`AND`).
* `word1 OR word2` — either word may appear.
* `-word` or `NOT word` — exclude files containing the word.
* `prefix*` — wildcard prefix matching.

---

## Polski

Szybka wieloplatformowa (Windows / Linux) wyszukiwarka desktopowa do kodu źródłowego, dokumentów biurowych i archiwów zbudowana w **Rust**, **Tantivy** i **egui**.

### Główne funkcje
* **Zarządzanie wieloma indeksami (`.search_index/<nazwa>/`):**
  * Tworzenie niezależnych profili indeksów (każdy zapisuje swoje foldery, rozszerzenia i ustawienia w `meta.cfg`).
  * Jednoczesne wyszukiwanie i aktualizacja wszystkich zaznaczonych (aktywnych) indeksów.
  * **Łączenie indeksów:** scala foldery i rozszerzenia aktywnych profili w jeden indeks (`nazwa1_nazwa2`) z opcją usunięcia indeksów źródłowych.
* **Szybkie indeksowanie przyrostowe:**
  * Strumieniowe skanowanie katalogów i wielowątkowe indeksowanie (`rayon`).
  * **Aktualizacja przyrostowa:** śledzi czas modyfikacji plików (`mtime`) i przetwarza tylko nowe lub zmienione pliki i archiwa.
  * **Interaktywne drzewo folderów:** wybór całych dysków lub podfolderów z kaskadowymi polami wyboru i filtrem nazw.
  * **Filtr plików binarnych:** automatycznie pomija pliki wykonywalne i binarne przy pustej masce rozszerzeń (`*`).
* **Obsługiwane formaty:**
  * **Kod źródłowy i tekst:** dowolne pliki tekstowe (`UTF-8` oraz `Windows-1251`).
  * **Dokumenty:** `.pdf`, Word (`.docx`), Excel / OpenOffice (`.xlsx`, `.xls`, `.ods`, `.xlsm`, `.xlsb`).
  * **Archiwa:** `.zip`, `.7z`, `.tar`, `.tar.gz` / `.tgz`, `.rar` (w tym dokumenty wewnątrz archiwów ze ścieżką `archiwum::plik`).
* **Wyszukiwanie i podgląd:**
  * **Tryb natychmiastowy:** wyświetla listę plików w milisekundach, a pasujące linie wczytuje po kliknięciu.
  * **Filtr wyników po masce:** natychmiastowe filtrowanie znalezionych plików (`*.cpp, *test*, !*.bak`).
  * Rozróżnianie wielkości liter (`Aa`), całe słowa (`W`), wyrażenia regularne (`.*`) oraz historia wyszukiwania.

### Operatory wyszukiwania
* `"dokładna fraza"` — wyszukiwanie całej frazy.
* `słowo1 słowo2` — oba słowa muszą wystąpić w pliku (`AND`).
* `słowo1 OR słowo2` — dowolne ze słów.
* `-słowo` lub `NOT słowo` — wyklucza pliki zawierające dane słowo.
* `prefiks*` — wyszukiwanie z symbolem wieloznacznym.

---

## Italiano

Motore di ricerca desktop multipiattaforma (Windows / Linux) veloce per codice sorgente, documenti d'ufficio e archivi realizzato in **Rust**, **Tantivy** ed **egui**.

### Caratteristiche principali
* **Gestione multi-indice (`.search_index/<nome>/`):**
  * Creazione di più profili di indice indipendenti (ciascuno salva cartelle, estensioni e impostazioni in `meta.cfg`).
  * Ricerca e aggiornamento simultanei su tutti gli indici selezionati (attivi).
  * **Unione degli indici:** unisce cartelle ed estensioni dei profili attivi in un unico indice (`nome1_nome2`) con possibilità di eliminare gli indici originali.
* **Indicizzazione incrementale veloce:**
  * Scansione in streaming delle directory e indicizzazione multi-thread (`rayon`).
  * **Aggiornamento incrementale:** rileva la data di modifica dei file (`mtime`) e rielabora solo i file e gli archivi nuovi o modificati.
  * **Albero interattivo delle cartelle:** selezione di interi dischi o sottocartelle con caselle di controllo a cascata e filtro per nome.
  * **Filtro file binari:** ignora automaticamente eseguibili e file binari quando non è impostato alcun filtro estensioni (`*`).
* **Formati supportati:**
  * **Codice sorgente e testo:** qualsiasi file di testo (`UTF-8` e `Windows-1251`).
  * **Documenti:** `.pdf`, Word (`.docx`), Excel / OpenOffice (`.xlsx`, `.xls`, `.ods`, `.xlsm`, `.xlsb`).
  * **Archivi:** `.zip`, `.7z`, `.tar`, `.tar.gz` / `.tgz`, `.rar` (inclusi i documenti all'interno degli archivi con percorso `archivio::file`).
* **Ricerca e anteprima:**
  * **Modalità istantanea:** mostra l'elenco dei file in millisecondi e carica le righe corrispondenti al clic.
  * **Filtro risultati per maschera:** filtraggio immediato dei file trovati (`*.cpp, *test*, !*.bak`).
  * Distinzione maiuscole/minuscole (`Aa`), parola intera (`W`), espressioni regolari (`.*`) e cronologia delle ricerche.

### Operatori di ricerca
* `"frase esatta"` — cerca la frase esatta.
* `parola1 parola2` — entrambe le parole devono essere presenti nel file (`AND`).
* `parola1 OR parola2` — almeno una delle due parole.
* `-parola` o `NOT parola` — esclude i file che contengono la parola.
* `prefisso*` — ricerca con carattere jolly.

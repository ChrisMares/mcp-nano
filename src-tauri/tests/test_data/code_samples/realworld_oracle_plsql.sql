/*
Uses DBMS_RANDOM to generate random integers and strings, but also ensures 
no duplicates and passes back results in a collection. More info on DBMS_RANDOM 
here: http://docs.oracle.com/database/121/ARPLS/d_random.htm#ARPLS040
*/

-- Randomizer Package Specfiication
-- You decide if you want distinct values or not.
CREATE OR REPLACE PACKAGE randomizer  
/*  
| Overview: Simple API to generate collections of random values, unique if desired. 
|  
| Author: Steven Feuerstein  
*/  
IS  
   TYPE integer_aat IS TABLE OF PLS_INTEGER  
      INDEX BY PLS_INTEGER;  
  
   TYPE date_aat IS TABLE OF DATE  
      INDEX BY PLS_INTEGER;  
  
   SUBTYPE maxvarchar2 IS VARCHAR2 (32767);  
  
   TYPE maxvarchar2_aat IS TABLE OF maxvarchar2  
      INDEX BY PLS_INTEGER;  
  
   TYPE maxvarchar2_by_string_aat IS TABLE OF maxvarchar2  
      INDEX BY maxvarchar2;  
  
   /* String types based on DBMS_RANDOM.STRING:  
      u - uppercase  
      l - lowercase  
      a - mixed case  
      x - mix of uppercase and digits  
      p - any printable character  
   */  
   FUNCTION random_strings (  
      count_in             IN   PLS_INTEGER DEFAULT 100  
    , min_length_in        IN   PLS_INTEGER DEFAULT 1  
    , max_length_in        IN   PLS_INTEGER DEFAULT 100  
    , string_type_in       IN   VARCHAR2  
            DEFAULT NULL                        /* any printable character */  
    , distinct_values_in   IN   BOOLEAN DEFAULT TRUE  
   )  
      RETURN maxvarchar2_aat;  
  
   FUNCTION random_integers (  
      count_in             IN   PLS_INTEGER DEFAULT 100  
    , min_value_in         IN   PLS_INTEGER DEFAULT 1  
    , max_value_in         IN   PLS_INTEGER DEFAULT 1000  
    , distinct_values_in   IN   BOOLEAN DEFAULT TRUE  
   )  
      RETURN integer_aat;  
  
   FUNCTION random_dates (  
      count_in             IN   PLS_INTEGER DEFAULT 100  
    , min_value_in         IN   DATE DEFAULT SYSDATE - 500  
    , max_value_in         IN   DATE DEFAULT SYSDATE + 500  
    , distinct_values_in   IN   BOOLEAN DEFAULT TRUE  
   )  
      RETURN date_aat;  
  
   PROCEDURE random_verifier (  
      count_in         IN   PLS_INTEGER DEFAULT 100  
    , min_length_in    IN   PLS_INTEGER DEFAULT 1  
    , max_length_in    IN   PLS_INTEGER DEFAULT 100  
    , string_type_in   IN   VARCHAR2 DEFAULT NULL  
    , min_integer_in   IN   PLS_INTEGER DEFAULT 1  
    , max_integer_in   IN   PLS_INTEGER DEFAULT 1000  
    , min_date_in      IN   DATE DEFAULT SYSDATE - 500  
    , max_date_in      IN   DATE DEFAULT SYSDATE + 500  
   );  
END randomizer; 
/

-- Randomizer Package Body
-- The DBMS_RANDOM package makes it easy.
CREATE OR REPLACE PACKAGE BODY randomizer  
/*  
| Overview: generates collections of random values  
|  
| Author: Steven Feuerstein  
*/  
IS  
   PROCEDURE span_assert (count_in IN PLS_INTEGER, span_in IN PLS_INTEGER)  
   IS  
   BEGIN  
      IF count_in > span_in  
      THEN  
         raise_application_error  
            (-20000  
           ,    'Random generation error: you have requested '  
             || count_in  
             || ' distinct random values, but your min-max specification allows for only '  
             || span_in  
             || ' distinct values.'  
            );  
      END IF;  
   END span_assert;  
  
   FUNCTION random_strings (  
      count_in             IN   PLS_INTEGER DEFAULT 100  
    , min_length_in        IN   PLS_INTEGER DEFAULT 1  
    , max_length_in        IN   PLS_INTEGER DEFAULT 100  
    , string_type_in       IN   VARCHAR2 DEFAULT NULL  
    , distinct_values_in   IN   BOOLEAN DEFAULT TRUE  
   )  
      RETURN maxvarchar2_aat  
   IS  
      l_value       maxvarchar2;  
      l_values      maxvarchar2_aat;  
      l_used        maxvarchar2_by_string_aat;  
      l_hit_count   PLS_INTEGER               DEFAULT 0;  
   BEGIN  
      -- span_assert (count_in, max_length_in - min_length_in);  
      WHILE (l_values.COUNT < count_in)  
      LOOP  
         l_value :=  
            DBMS_RANDOM.STRING (string_type_in  
                              , DBMS_RANDOM.VALUE (min_length_in  
                                                 , max_length_in  
                                                  )  
                               );  
  
         IF distinct_values_in  
         THEN  
            IF l_used.EXISTS (l_value)  
            THEN  
               l_hit_count := l_hit_count + 1;  
  
               IF l_hit_count >= count_in * 5  
               THEN  
                  raise_application_error  
                           (-20000  
                          ,    'Random generation error: Unable to generate '  
                            || count_in  
                            || ' distinct strings with min and max lengths '  
                            || min_length_in  
                            || ' and '  
                            || max_length_in  
                            || '.'  
                           );  
               END IF;  
            ELSE  
               /* Add a new one */  
               l_values (l_values.COUNT + 1) := l_value;  
               l_used (l_value) := l_value;  
            END IF;  
         ELSE  
            /* Add a new one */  
            l_values (l_values.COUNT + 1) := l_value;  
         END IF;  
      END LOOP;  
  
      RETURN l_values;  
   END random_strings;  
  
   FUNCTION random_integers (  
      count_in             IN   PLS_INTEGER DEFAULT 100  
    , min_value_in         IN   PLS_INTEGER DEFAULT 1  
    , max_value_in         IN   PLS_INTEGER DEFAULT 1000  
    , distinct_values_in   IN   BOOLEAN DEFAULT TRUE  
   )  
      RETURN integer_aat  
   IS  
      l_value       PLS_INTEGER;  
      l_values      integer_aat;  
      l_used        maxvarchar2_by_string_aat;  
      l_hit_count   PLS_INTEGER               DEFAULT 0;  
   BEGIN  
      span_assert (count_in, max_value_in - min_value_in + 1);  
  
      WHILE (l_values.COUNT < count_in)  
      LOOP  
         l_value := DBMS_RANDOM.VALUE (min_value_in, max_value_in);  
  
         IF distinct_values_in  
         THEN  
            IF l_used.EXISTS (l_value)  
            THEN  
               l_hit_count := l_hit_count + 1;  
  
               IF l_hit_count >= count_in * 5  
               THEN  
                  raise_application_error  
                           (-20000  
                          ,    'Random generation error: Unable to generate '  
                            || count_in  
                            || ' distinct integers with min and max values '  
                            || min_value_in  
                            || ' and '  
                            || max_value_in  
                            || '.'  
                           );  
               END IF;  
            ELSE  
               /* Add a new one */  
               l_values (l_values.COUNT + 1) := l_value;  
               l_used (l_value) := l_value;  
            END IF;  
         ELSE  
            /* Add a new one */  
            l_values (l_values.COUNT + 1) := l_value;  
         END IF;  
      END LOOP;  
  
      RETURN l_values;  
   END random_integers;  
  
   FUNCTION random_dates (  
      count_in             IN   PLS_INTEGER DEFAULT 100  
    , min_value_in         IN   DATE DEFAULT SYSDATE - 500  
    , max_value_in         IN   DATE DEFAULT SYSDATE + 500  
    , distinct_values_in   IN   BOOLEAN DEFAULT TRUE  
   )  
      RETURN date_aat  
   IS  
      l_values      date_aat;  
      l_date_diff   NUMBER                    := max_value_in - min_value_in;  
      l_value       DATE;  
      l_used        maxvarchar2_by_string_aat;  
      l_hit_count   PLS_INTEGER               DEFAULT 0;  
   BEGIN  
      span_assert (count_in, max_value_in - min_value_in + 1);  
  
      WHILE (l_values.COUNT < count_in)  
      LOOP  
         l_value := min_value_in + DBMS_RANDOM.VALUE (1, l_date_diff);  
  
         IF distinct_values_in  
         THEN  
            IF l_used.EXISTS (TO_CHAR (l_value, 'YYYYMMDDHH24MISS'))  
            THEN  
               l_hit_count := l_hit_count + 1;  
  
               IF l_hit_count >= count_in * 5  
               THEN  
                  raise_application_error  
                           (-20000  
                          ,    'Random generation error: Unable to generate '  
                            || count_in  
                            || ' distinct dates with min and max values '  
                            || min_value_in  
                            || ' and '  
                            || max_value_in  
                            || '.'  
                           );  
               END IF;  
            ELSE  
               /* Add a new one */  
               l_values (l_values.COUNT + 1) := l_value;  
               l_used (TO_CHAR (l_value, 'YYYYMMDDHH24MISS')) := l_value;  
            END IF;  
         ELSE  
            /* Add a new one */  
            l_values (l_values.COUNT + 1) := l_value;  
         END IF;  
      END LOOP;  
  
      RETURN l_values;  
   END random_dates;  
  
   PROCEDURE random_verifier (  
      count_in         IN   PLS_INTEGER DEFAULT 100  
    , min_length_in    IN   PLS_INTEGER DEFAULT 1  
    , max_length_in    IN   PLS_INTEGER DEFAULT 100  
    , string_type_in   IN   VARCHAR2 DEFAULT NULL  
    , min_integer_in   IN   PLS_INTEGER DEFAULT 1  
    , max_integer_in   IN   PLS_INTEGER DEFAULT 1000  
    , min_date_in      IN   DATE DEFAULT SYSDATE - 500  
    , max_date_in      IN   DATE DEFAULT SYSDATE + 500  
   )  
   IS  
      l_strings    maxvarchar2_aat;  
      l_integers   integer_aat;  
      l_dates      date_aat;  
   BEGIN  
      l_strings := random_strings (count_in, min_length_in, max_length_in);  
      l_integers :=  
                   random_integers (count_in, min_integer_in, max_integer_in);  
      l_dates := random_dates (count_in, min_date_in, max_date_in);  
      DBMS_OUTPUT.put_line ('Random Strings:');  
  
      FOR indx IN l_strings.FIRST .. l_strings.LAST  
      LOOP  
         DBMS_OUTPUT.put_line (l_strings (indx));  
      END LOOP;  
  
      DBMS_OUTPUT.put_line ('Random Integers:');  
  
      FOR indx IN l_integers.FIRST .. l_integers.LAST  
      LOOP  
         DBMS_OUTPUT.put_line (l_integers (indx));  
      END LOOP;  
  
      DBMS_OUTPUT.put_line ('Random Dates:');  
  
      FOR indx IN l_dates.FIRST .. l_dates.LAST  
      LOOP  
         DBMS_OUTPUT.put_line (TO_CHAR (l_dates (indx), 'YYYYMMDDHH24MISS'));  
      END LOOP;  
   END random_verifier;  
END randomizer; 
/

-- Generate Random Strings
DECLARE 
   l_strings   randomizer.maxvarchar2_aat; 
BEGIN 
   l_strings := 
      randomizer.random_strings (count_in                => 100 
                               , min_length_in           => 3 
                               , max_length_in           => 20 
                               , string_type_in          => 'x' 
                               , distinct_values_in      => TRUE 
                                ); 
 
   FOR indx IN 1 .. l_strings.COUNT 
   LOOP 
      DBMS_OUTPUT.put_line (l_strings (indx)); 
   END LOOP; 
END; 
/

-- Generate Random Integers
DECLARE 
   l_integers   randomizer.integer_aat; 
BEGIN 
   l_integers := 
      randomizer.random_integers (count_in                => 25 
                                , min_value_in           => 1 
                                , max_value_in           => 25 
                                , distinct_values_in      => TRUE 
                                 ); 
 
   FOR indx IN 1 .. l_integers.COUNT 
   LOOP 
      DBMS_OUTPUT.put_line (l_integers (indx)); 
   END LOOP; 
END; 
/


/*
This is a PL/SQL implementation to tokenize a string, based on a delimiter c
haracter, into a set of "tokens". Two tokenizers are being provided: 
One for VARCHAR2, one for CLOB. Both can be used procedurally in a 
PL/SQL loop or in SQL as a table function.

Created by Carsten Czarski
*/

-- Create type to describe a table row
-- This type describes a row of the String Tokenizers' result table.
create type token_t as object(  
  token_text varchar2(4000),  
  start_pos  number,  
  length     number  
) 
/

-- Create a table type to describe the result set
create type token_list as table of token_t 
/

-- CLOB Tokenizer: Type definition
/*
The String tokenizer is being implemented as two object types. One is for 
tokenizing CLOBs, the other one for tokenizing VARCHAR2s. The functionality is 
contained in its static and member functions. The types can be used procedurally 
or as a SQL table function.
*/

create type clob_tokenizer as object(  
  value_string       clob,  
  delimiter          varchar2(10),  
  parser_current_pos number,  
  last_token         varchar2(4000),  
  constructor function clob_tokenizer (p_string in clob, p_delim in varchar2) 
     return self as result,  
  member function has_more_tokens return number,  
  member function next_token(self in out nocopy clob_tokenizer) return varchar2,  
  static function all_tokens (p_string in clob, p_delim in varchar2) 
     return token_list pipelined parallel_enable,  
  static function all_tokens_cur (p_cursor in sys_refcursor, p_delim in varchar2) 
     return token_list pipelined parallel_enable (partition p_cursor by any)  
); 
/

-- CLOB tokenizer type implementation
-- The type body contains the actual implementations for the static and member procedures.
create or replace type body clob_tokenizer is  
  constructor function clob_tokenizer (p_string in clob, p_delim in varchar2) return self as result as  
  begin  
    self.value_string := p_string;  
    self.delimiter := p_delim;  
    self.parser_current_pos := 1;  
    self.last_token := null;  
    return ;  
  end;  
      
  member function has_more_tokens return number as  
  begin  
    if self.parser_current_pos <= dbms_lob.getlength(value_string) then   
      return 1;  
    else   
      return 0;  
    end if;  
  end;  
  
  member function next_token(self in out nocopy clob_tokenizer) return varchar2 is  
    l_next_delim_pos   number;  
    l_token            varchar2(4000);  
  begin  
    if self.has_more_tokens() = 1 then   
      l_next_delim_pos := dbms_lob.instr(self.value_string, self.delimiter, self.parser_current_pos);  
      if l_next_delim_pos = 0 then  
        l_token := dbms_lob.substr(  
          lob_loc => self.value_string,   
          amount  => (dbms_lob.getlength(self.value_string) - self.parser_current_pos) + 1,    
          offset  => self.parser_current_pos  
        );  
        parser_current_pos := dbms_lob.getlength(self.value_string) + 1;   
      else   
        l_token := dbms_lob.substr(  
          lob_loc => self.value_string,   
          amount  => l_next_delim_pos  - self.parser_current_pos,   
          offset  => self.parser_current_pos  
        );  
        parser_current_pos := l_next_delim_pos + length(self.delimiter);  
      end if;  
    else   
      l_token := null;  
    end if;  
    self.last_token := l_token;  
    return l_token;  
  end;  
  
  static function all_tokens (p_string in clob, p_delim in varchar2) 
       return token_list pipelined parallel_enable is  
    l_st clob_tokenizer := clob_tokenizer(p_string, p_delim);  
    l_startpos number;  
    l_token    varchar2(4000);  
  begin  
    while l_st.has_more_tokens = 1 loop  
      l_startpos := l_st.parser_current_pos;  
      l_token := l_st.next_token();  
      pipe row (token_t(l_token, l_startpos, nvl(length(l_token),0)));  
    end loop;  
    return;  
  end;  
  
  static function all_tokens_cur (p_cursor in sys_refcursor, p_delim in varchar2) 
        return token_list pipelined parallel_enable (partition p_cursor by any) is  
    l_st       clob_tokenizer;  
    l_string   clob;  
    l_startpos number;  
    l_token    varchar2(4000);  
  begin  
    loop  
      fetch p_cursor into l_string;    
      exit when p_cursor%notfound;  
       
      l_st := clob_tokenizer(l_string, p_delim);  
      while l_st.has_more_tokens = 1 loop  
        l_startpos := l_st.parser_current_pos;  
        l_token := l_st.next_token();  
        pipe row (token_t(l_token, l_startpos, nvl(length(l_token),0)));  
      end loop;  
    end loop;  
    return;  
  end;  
  
end; 
/

-- VARCHAR2 Tokenizer: Type definition
/*
The String tokenizer is being implemented as two object types. One is for 
tokenizing CLOBs, the other one for tokenizing VARCHAR2s. The functionality is 
contained in its static and member functions. The types can be used procedurally 
or as a SQL table function.
*/

create type string_tokenizer as object(  
  value_string       varchar2(4000),  
  delimiter          varchar2(10),  
  parser_current_pos number,  
  last_token         varchar2(4000),  
  constructor function string_tokenizer (p_string in varchar2, p_delim in varchar2) 
     return self as result,  
  member function has_more_tokens(self in out nocopy string_tokenizer) return number,  
  member function next_token(self in out nocopy string_tokenizer) return varchar2,  
  static function all_tokens (p_string in varchar2, p_delim in varchar2) 
     return token_list pipelined parallel_enable,  
  static function all_tokens_cur (p_cursor in sys_refcursor, p_delim in varchar2) 
     return token_list pipelined parallel_enable (partition p_cursor by any)  
); 
/

-- VARCHAR2 tokenizer type implementation
-- The type body contains the actual implementations for the static and member procedures.
create or replace type body string_tokenizer is  
  constructor function string_tokenizer (p_string in varchar2, p_delim in varchar2) 
     return self as result as  
  begin  
    self.value_string := p_string;  
    self.delimiter := p_delim;  
    self.parser_current_pos := 1;  
    self.last_token := null;  
    return ;  
  end;  
      
  member function has_more_tokens(self in out nocopy string_tokenizer) return number as  
  begin  
    if self.parser_current_pos <= length(value_string) then   
      return 1;  
    else   
      return 0;  
    end if;  
  end;  
  
  member function next_token(self in out nocopy string_tokenizer) return varchar2 as  
    l_next_delim_pos   number;  
    l_next_enclose_pos number;  
    l_token            varchar2(4000);  
  begin  
    if self.has_more_tokens() = 1 then   
      l_next_delim_pos := instr(self.value_string, self.delimiter, self.parser_current_pos);  
      if l_next_delim_pos = 0 then  
        l_token := substr(value_string, self.parser_current_pos);  
        parser_current_pos := length(self.value_string) + 1;   
      else   
        l_token := substr(self.value_string, self.parser_current_pos, 
                             l_next_delim_pos  - self.parser_current_pos);  
        parser_current_pos := l_next_delim_pos + length(self.delimiter);  
      end if;  
    else   
      l_token := null;  
    end if;  
    self.last_token := l_token;  
    return l_token;  
  end;  
  
  static function all_tokens (p_string in varchar2, p_delim in varchar2) 
       return token_list pipelined parallel_enable is  
    l_st string_tokenizer := string_tokenizer(p_string, p_delim);  
    l_startpos number;  
    l_token    varchar2(4000);  
  begin  
    while l_st.has_more_tokens = 1 loop  
      l_startpos := l_st.parser_current_pos;  
      l_token := l_st.next_token();  
      pipe row (token_t(l_token, l_startpos, nvl(length(l_token),0)));  
    end loop;  
    return;  
  end;  
  
  static function all_tokens_cur (p_cursor in sys_refcursor, p_delim in varchar2) 
        return token_list pipelined parallel_enable (partition p_cursor by any) is  
    l_st       string_tokenizer;  
    l_string   varchar2(4000);  
    l_startpos number;  
    l_token    varchar2(4000);  
  begin  
    loop  
      fetch p_cursor into l_string;    
      exit when p_cursor%notfound;  
       
      l_st := string_tokenizer(l_string, p_delim);  
      while l_st.has_more_tokens = 1 loop  
        l_startpos := l_st.parser_current_pos;  
        l_token := l_st.next_token();  
        pipe row (token_t(l_token, l_startpos, nvl(length(l_token),0)));  
      end loop;  
    end loop;  
    return;  
  end;  
end; 
/

-- Using STRING_TOKENIZER as table function.
-- This is the table function example for STRING_TOKENIZER. It tokenized a string with " " as the delimiter.
select rownum, token_text, start_pos, length  
from table(string_tokenizer.all_tokens('The quick brown fox jumps over the lazy dog.', ' ') ) ;

-- Using STRING_TOKENIZER as table function
-- This is the table function example for STRING_TOKENIZER. It tokenized a string with "#" as the delimiter.
select rownum, token_text, start_pos, length 
from table(string_tokenizer.all_tokens('##a#b#c#d#e#f##', '#') ) ;

-- Procedural use of STRING_TOKENIZER
-- This example uses the STRING_TOKENIZER within a PLSQL WHILE loop. The loop is 
-- running until HAS_MORE_TOKENS() returns zero and NEXT_TOKEN() returns the next token in the string.
create or replace procedure st_tester (p_string in varchar2, p_delim in varchar2) is 
  v_st string_tokenizer := string_tokenizer(p_string, p_delim); 
  v_cnt pls_integer := 0; 
begin 
  while v_st.has_more_tokens() = 1 loop 
    dbms_output.put_line(v_cnt||': '||v_st.next_token()); 
    v_cnt := v_cnt + 1; 
  end loop; 
end; 
/

-- Procedural use of STRING_TOKENIZER
-- This example uses the STRING_TOKENIZER within a PLSQL WHILE loop. The loop is 
-- running until HAS_MORE_TOKENS() returns zero and NEXT_TOKEN() returns the next token in the string.
begin 
  st_tester('The quick brown fox jumps over the lazy dog.', ' '); 
end;
/

